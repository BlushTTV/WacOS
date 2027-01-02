//! O conflito de nomes ao copiar ou mover, de qualquer programa que use as operações de arquivo do Windows, na
//! pergunta do Finder: "Já existe um item chamado “x” neste local." com Manter Ambos, Parar e Substituir (Ignorar à
//! esquerda) e "Aplicar a Todos" quando há vários. A resposta aperta os botões da janela do Windows (fora da tela) pela
//! UI Automation, sem depender do idioma:
//!  - "Substituir ou Ignorar Arquivos" (o bloco da janela de progresso, progresso.rs): IdTileKeepSource / KeepDest;
//!  - Manter Ambos, ou vários arquivos (cada um perguntado pelo nome): IdTileDecideForEach abre "N Conflitos de Arquivo" (uma #32770
//!    com uma caixa de marcar por lado e por arquivo); marcamos os lados como o Mac respondeu e apertamos Continuar;
//!  - o "Copiar Arquivo" antigo (#32770 com "Copiar e Substituir", "Não copiar", "Copiar, mas manter os dois",
//!    usado pelas pastas zip): o mesmo alerta, a resposta no botão dele.
//! Se algo não bater (outra versão do Windows, programa elevado), a janela do Windows volta para a tela.
//! `conflito_mac=0` desliga (volta a janela do Windows).
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use comum::windows::core::*;
use comum::windows::Win32::Foundation::*;
use comum::windows::Win32::System::Com::*;
use comum::windows::Win32::UI::Accessibility::*;
use comum::windows::Win32::UI::WindowsAndMessaging::*;
use comum::*;

use crate::{alertas, liquid, log, semwin, shell};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Escolha {
    Substituir,
    Ignorar,
    Ambos,
    Parar,
}
/// o que já se sabe da cópia de um processo (o "Conflitos de Arquivo" que vem depois usa)
#[derive(Clone, Debug)]
struct Plano {
    /// a resposta para todos; None: perguntar arquivo por arquivo, pelo nome
    todos: Option<Escolha>,
    mover: bool,
    /// o bloco da janela de progresso e a chave dele em PERGUNTADOS
    win: isize,
    tile: String,
    chave: String,
}
static PLANOS: Mutex<Option<HashMap<u32, (Plano, Instant)>>> = Mutex::new(None);
static PERGUNTADOS: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

pub fn ligado() -> bool {
    shell::setting("conflito_mac", "1") != "0" && shell::setting("alertas_mac", "1") != "0" && !liquid::leopard()
}
fn pid_de(h: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut pid));
    }
    pid
}
fn guarda_plano(pid: u32, p: Plano) {
    let mut g = PLANOS.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    m.retain(|_, (_, t)| t.elapsed() < Duration::from_secs(120));
    m.insert(pid, (p, Instant::now()));
}
fn pega_plano(pid: u32) -> Option<Plano> {
    let mut g = PLANOS.lock().unwrap();
    g.as_mut().and_then(|m| m.remove(&pid)).filter(|(_, t)| t.elapsed() < Duration::from_secs(120)).map(|(p, _)| p)
}
/// a resposta foi dada e o "Conflitos de Arquivo" deste processo ainda não apareceu
fn tem_plano(pid: u32) -> bool {
    PLANOS.lock().unwrap().as_ref().and_then(|m| m.get(&pid)).is_some_and(|(_, t)| t.elapsed() < Duration::from_secs(120))
}
/// o nome entre aspas da frase ("The destination already has a file named “x”")
pub fn nome_entre_aspas(t: &str) -> Option<String> {
    let a = t.find(['"', '“'])?;
    let resto = &t[a + t[a..].chars().next()?.len_utf8()..];
    let b = resto.rfind(['"', '”'])?;
    (b > 0).then(|| resto[..b].to_string())
}
/// quantos conflitos a frase diz ("The destination has 3 files with the same names"); 1 se não diz
pub fn quantos(t: &str) -> usize {
    if nome_entre_aspas(t).is_some() {
        return 1;
    }
    // "1.234", "1,234" e "1 234" (espaço fixo) são um número só
    let sep = |c: char| matches!(c, '.' | ',' | '\'' | '’' | '\u{a0}' | '\u{202f}');
    let n: String = t.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || sep(*c)).filter(|c| c.is_ascii_digit()).collect();
    n.parse::<usize>().unwrap_or(1).max(1)
}
fn has(s_: &str, p: &str) -> bool {
    s_.to_lowercase().contains(&p.to_lowercase())
}

/// `aberta`: a pergunta espera a resposta; senão o Windows tem 4 s para seguir, e depois a janela dele volta
fn marca_perguntado(chave: &str, aberta: bool) {
    let t = Instant::now() + Duration::from_secs(if aberta { 3600 } else { 0 });
    PERGUNTADOS.lock().unwrap().get_or_insert_with(HashMap::new).insert(chave.to_string(), t);
}

// ---------------------------------------------------------------- a pergunta do Mac (thread da interface)

/// monta e abre a pergunta, no alerta padrão do Shell (alertas::perguntar, o mesmo do Esvaziar Lixeira): Substituir
/// (o azul), Manter Ambos, Ignorar e Parar (Esc), empilhados como no Mac. `resto`: quantos conflitos ainda faltam além
/// deste (mostra o Aplicar a Todos). `win`: a janela do Windows que espera a resposta
fn pergunta_ui(win: HWND, nome: &str, mover: bool, resto: usize, f: Box<dyn FnOnce(Escolha, bool)>) -> bool {
    let titulo = if nome.is_empty() { tr("Já existe um item com este nome neste local.") } else { format!("{}{nome}{}", tr("Já existe um item chamado “"), tr("” neste local.")) };
    let texto = if mover { tr("Deseja substituí-lo pelo que você está movendo?") } else { tr("Deseja substituí-lo pelo que você está copiando?") };
    let mut opcoes = Vec::new();
    if resto > 0 {
        opcoes.push(alertas::Opcao { texto: format!("{} ({})", tr("Aplicar a Todos"), resto + 1), marcado: false, radio: false });
    }
    // a ordem da lista é a das respostas abaixo
    let p = alertas::Pergunta {
        titulo,
        info: texto,
        botoes: vec![(tr("Manter Ambos"), 0), (tr("Parar"), 0), (tr("Substituir"), 0), (tr("Ignorar"), 0)],
        padrao: 2,
        cancelar: Some(1),
        opcoes,
        icone: format!("doc:{}", if nome.is_empty() { "x.txt" } else { nome }),
        ..Default::default()
    };
    let mut f = Some(f);
    let ok = alertas::perguntar(
        p,
        HWND::default(),
        None,
        Box::new(move |b, marc| {
            let todos = marc.first().copied().unwrap_or(false);
            let esc = match b {
                0 => Escolha::Ambos,
                2 => Escolha::Substituir,
                3 => Escolha::Ignorar,
                _ => Escolha::Parar,
            };
            if let Some(f) = f.take() {
                f(esc, todos);
            }
        }),
        None,
    );
    if ok {
        alertas::vigiar(win);
    }
    ok
}
/// a mesma pergunta pedida de uma thread: espera a resposta (None: não deu para perguntar)
fn pergunta_da_thread(win: HWND, nome: String, mover: bool, resto: usize) -> Option<(Escolha, bool)> {
    let (tx, rx) = mpsc::channel::<Option<(Escolha, bool)>>();
    let tx2 = tx.clone();
    let win = win.0 as isize;
    shell::na_interface(Box::new(move || {
        let tx3 = tx2.clone();
        let ok = pergunta_ui(HWND(win as *mut _), &nome, mover, resto, Box::new(move |e, t| {
            let _ = tx3.send(Some((e, t)));
        }));
        if !ok {
            let _ = tx2.send(None);
        }
    }));
    drop(tx);
    rx.recv_timeout(Duration::from_secs(1800)).ok().flatten()
}

// ---------------------------------------------------------------- 1. o bloco "Substituir ou Ignorar" (progresso.rs)

/// o bloco de conflito da janela de progresso (lido por progresso.rs). true: a pergunta do Mac está cuidando (a janela
/// do Windows fica fora da tela); false: a do Windows volta
pub fn pergunta(win: isize, tile: &str, texto: &str, item: &str, start: &str) -> bool {
    if !ligado() {
        return false;
    }
    let chave = format!("{win}|{tile}|{texto}|{item}");
    {
        let mut g = PERGUNTADOS.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        if let Some(t) = m.get(&chave) {
            // já perguntado: se a resposta não pegou em 4 s, a do Windows volta (rede de segurança)
            return t.elapsed() < Duration::from_secs(4);
        }
        if alertas::aberto() {
            return false;
        }
        if m.len() > 200 {
            m.clear();
        }
        m.insert(chave.clone(), Instant::now() + Duration::from_secs(3600));
    }
    let nome = nome_entre_aspas(texto).unwrap_or_else(|| item.to_string());
    let mover = has(start, "Moving") || has(start, "Movendo") || has(start, "Mover");
    let n = quantos(texto);
    let pid = pid_de(HWND(win as *mut _));
    let plano = Plano { todos: None, mover, win, tile: tile.to_string(), chave: chave.clone() };
    if n > 1 {
        // esta janela só diz quantos são; os nomes estão na lista, e a pergunta sai de lá (conflitos_de_arquivo)
        marca_perguntado(&chave, false);
        guarda_plano(pid, plano);
        log!("conflito: {n} arquivos, a pergunta sai da lista");
        crate::progresso::comando(win, tile, "IdTileDecideForEach");
        return true;
    }
    let ok = pergunta_ui(
        HWND(win as *mut _),
        &nome,
        mover,
        0,
        Box::new(move |e, _| {
            marca_perguntado(&plano.chave, false);
            let (win, tile) = (plano.win, plano.tile.clone());
            let botao = match e {
                Escolha::Parar => "eltCancelButton",
                Escolha::Substituir => "IdTileKeepSource",
                Escolha::Ignorar => "IdTileKeepDest",
                Escolha::Ambos => {
                    guarda_plano(pid, Plano { todos: Some(e), ..plano });
                    "IdTileDecideForEach"
                }
            };
            log!("conflito: {e:?} -> {botao}");
            crate::progresso::comando(win, &tile, botao);
        }),
    );
    if !ok {
        if let Some(m) = PERGUNTADOS.lock().unwrap().as_mut() {
            m.remove(&chave);
        }
        return false;
    }
    log!("conflito: \"{nome}\" na pergunta do Finder");
    true
}

// ---------------------------------------------------------------- 2. as #32770: "Conflitos de Arquivo" e o "Copiar Arquivo" antigo

/// as janelas que uma thread está vendo agora
static VENDO: Mutex<Option<HashSet<isize>>> = Mutex::new(None);
/// as caixas de um arquivo no "Conflitos de Arquivo"
const CAIXA_ORIGEM: &str = "eltTileSourceCheckbox";

/// o "Conflitos de Arquivo", pelos ids dos elementos (alertas.rs o deixa para cá)
pub fn eh_conflitos<'a>(mut ids: impl Iterator<Item = &'a str>) -> bool {
    ids.any(|i| i == CAIXA_ORIGEM)
}
/// uma #32770 do próprio Shell: a mesa copia neste processo. Só interessa a que vem depois da resposta
pub fn olhar_propria(h: HWND) {
    if tem_plano(pid_de(h)) && semwin::tira_da_tela(h).is_some() {
        olhar(h);
    }
}
/// uma #32770 apareceu (semwin.rs): numa thread, vê se é uma das duas e responde pela pergunta do Mac
pub fn olhar(h: HWND) {
    if !ligado() {
        return;
    }
    let exe = semwin::exe_de(h);
    // as operações de arquivo do Windows rodam no Explorer e em qualquer programa (dllhost, o próprio app)
    if exe.is_empty() {
        return;
    }
    let hh = h.0 as isize;
    if !VENDO.lock().unwrap().get_or_insert_with(HashSet::new).insert(hh) {
        return;
    }
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        trata(HWND(hh as *mut _));
        CoUninitialize();
        if let Some(v) = VENDO.lock().unwrap().as_mut() {
            v.remove(&hh);
        }
    });
}
struct El {
    e: IUIAutomationElement,
    id: String,
    nome: String,
    tipo: UIA_CONTROLTYPE_ID,
}
unsafe fn elementos(uia: &IUIAutomation, h: HWND) -> Vec<El> {
    let mut v = Vec::new();
    let Ok(root) = uia.ElementFromHandle(h) else { return v };
    let Ok(cond) = uia.CreateTrueCondition() else { return v };
    let Ok(cache) = uia.CreateCacheRequest() else { return v };
    for p in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_AutomationIdPropertyId] {
        let _ = cache.AddProperty(p);
    }
    let Ok(arr) = root.FindAllBuildCache(TreeScope_Descendants, &cond, &cache) else { return v };
    for i in 0..arr.Length().unwrap_or(0) {
        let Ok(e) = arr.GetElement(i) else { continue };
        let nome = e.CachedName().map(|b| b.to_string()).unwrap_or_default();
        let tipo = e.CachedControlType().unwrap_or_default();
        let id = e.CachedAutomationId().map(|b| b.to_string()).unwrap_or_default();
        v.push(El { e, id, nome, tipo });
    }
    v
}
unsafe fn aperta(e: &IUIAutomationElement) -> bool {
    if let Ok(inv) = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
        return inv.Invoke().is_ok();
    }
    if let Ok(lp) = e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
        return lp.DoDefaultAction().is_ok();
    }
    false
}
unsafe fn marcar(e: &IUIAutomationElement, on: bool) {
    let Ok(t) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) else { return };
    for _ in 0..2 {
        let st = t.CurrentToggleState().unwrap_or(ToggleState_Off);
        if (st == ToggleState_On) == on {
            return;
        }
        let _ = t.Toggle();
    }
}
fn eh_continuar(n: &str) -> bool {
    let l = n.to_lowercase().replace('&', "");
    ["continue", "continuar", "continuer", "fortsetzen", "weiter", "continua", "kontynuuj", "продолжить", "devam", "继续", "繼續", "続行", "계속"].iter().any(|p| l == *p || l.starts_with(p))
}
fn eh_substituir(n: &str) -> bool {
    let l = n.to_lowercase();
    l.contains("replace") || l.contains("substituir") || l.contains("reemplazar") || l.contains("remplacer") || l.contains("ersetzen") || l.contains("sostituisci")
}
fn eh_ambos(n: &str) -> bool {
    let l = n.to_lowercase();
    l.contains("keep both") || l.contains("manter os dois") || l.contains("manter ambos") || l.contains("conservar ambos") || l.contains("conserver les deux") || l.contains("beide")
}
fn eh_nao(n: &str) -> bool {
    let l = n.to_lowercase();
    l.starts_with("don't") || l.starts_with("don’t") || l.starts_with("não ") || l.starts_with("no ") || l.starts_with("ne pas") || l.starts_with("nicht")
}
fn eh_mover(n: &str) -> bool {
    let l = n.to_lowercase();
    l.contains("move") || l.contains("mover") || l.contains("déplacer") || l.contains("verschieben")
}
unsafe fn trata(h: HWND) {
    let Ok(uia) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) else { return };
    // os controles da DirectUI nascem um instante depois da janela
    let mut els = Vec::new();
    for _ in 0..8 {
        if !IsWindow(h).as_bool() {
            return;
        }
        els = elementos(&uia, h);
        if els.len() > 3 && IsWindowVisible(h).as_bool() {
            break;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    // a última caixa da janela ("Ignorar N arquivos com a mesma data e tamanho") não é de um lado nem de outro
    let caixas: Vec<&El> = els.iter().filter(|e| e.tipo == UIA_CheckBoxControlTypeId && e.id != "eltSkipCheckbox").collect();
    let continuar = els.iter().find(|e| e.tipo == UIA_ButtonControlTypeId && (e.id == "Continue" || eh_continuar(&e.nome)));
    let substituir = els.iter().find(|e| (e.tipo == UIA_ButtonControlTypeId || e.tipo == UIA_HyperlinkControlTypeId) && eh_substituir(&e.nome) && !eh_ambos(&e.nome));
    let ambos = els.iter().find(|e| (e.tipo == UIA_ButtonControlTypeId || e.tipo == UIA_HyperlinkControlTypeId) && eh_ambos(&e.nome));
    if caixas.len() >= 4 && continuar.is_some() {
        conflitos_de_arquivo(h, &els, &caixas, continuar.unwrap());
    } else if let (Some(s_), Some(a)) = (substituir, ambos) {
        copiar_arquivo(h, &els, s_, a);
    } else if pid_de(h) == std::process::id() || eh_conflitos(els.iter().map(|e| e.id.as_str())) {
        semwin::devolve(h); // já estava fora da tela
    }
}
/// "N Conflitos de Arquivo": duas caixas no alto (todos de um lado, todos do outro) e um par por arquivo
unsafe fn conflitos_de_arquivo(h: HWND, els: &[El], caixas: &[&El], continuar: &El) {
    let plano = pega_plano(pid_de(h));
    let _espera = plano.as_ref().map(|p| Espera::nova(&p.chave));
    let pares = (caixas.len() - 2) / 2;
    if pares == 0 || (caixas.len() - 2) % 2 != 0 {
        log!("conflito: \"Conflitos de Arquivo\" com {} caixas; fica a do Windows", caixas.len());
        semwin::devolve(h);
        return;
    }
    if semwin::tira_da_tela(h).is_none() {
        return;
    }
    // o nome de cada arquivo: o título do par; sem ele, o da caixa da esquerda ou o primeiro texto depois dela
    let nome_do_par = |k: usize| -> String {
        if let Some(t) = els.iter().filter(|e| e.id == "eltTileFileName").nth(k).filter(|e| !e.nome.trim().is_empty()) {
            return t.nome.trim().to_string();
        }
        let c = caixas[2 + 2 * k];
        if !c.nome.trim().is_empty() {
            return c.nome.trim().to_string();
        }
        let i = els.iter().position(|e| e.e.as_raw() == c.e.as_raw()).unwrap_or(0);
        els.iter().skip(i + 1).find(|e| e.tipo == UIA_TextControlTypeId && !e.nome.trim().is_empty()).map(|e| e.nome.trim().to_string()).unwrap_or_default()
    };
    let mover = plano.as_ref().map_or_else(|| els.iter().any(|e| eh_mover(&e.nome)), |p| p.mover);
    // com muitos, o Windows só monta os primeiros da lista; o título diz quantos são
    let mut t = [0u16; 200];
    let n = GetWindowTextW(h, &mut t).max(0) as usize;
    let total = quantos(&String::from_utf16_lossy(&t[..n])).max(pares);
    let mut respostas: Vec<Escolha> = Vec::with_capacity(pares);
    let mut todos = plano.as_ref().and_then(|p| p.todos);
    for k in 0..pares {
        if let Some(e) = todos {
            respostas.push(e);
            continue;
        }
        match pergunta_da_thread(h, nome_do_par(k), mover, total - k - 1) {
            None => {
                semwin::devolve(h);
                return;
            }
            Some((Escolha::Parar, _)) => {
                let _ = PostMessageW(h, WM_COMMAND, WPARAM(IDCANCEL.0 as usize), LPARAM(0));
                log!("conflito: parado no \"Conflitos de Arquivo\"");
                if let Some(p) = &plano {
                    // fechar a lista volta à pergunta da janela de progresso: a cópia para lá
                    for _ in 0..40 {
                        if !IsWindow(h).as_bool() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    crate::progresso::comando(p.win, &p.tile, "eltCancelButton");
                }
                return;
            }
            Some((e, t)) => {
                respostas.push(e);
                if t {
                    todos = Some(e);
                } else if total > pares {
                    // um a um, mas nem todos estão na lista montada: o resto fica na janela do Windows
                    let (a, b) = lados(e);
                    marcar(&caixas[2 + 2 * k].e, a);
                    marcar(&caixas[3 + 2 * k].e, b);
                    semwin::devolve(h);
                    log!("conflito: {total} arquivos um a um; fica a lista do Windows");
                    return;
                }
            }
        }
        if !IsWindow(h).as_bool() {
            return;
        }
    }
    // os lados de cada arquivo: Substituir = só o que chega; Ignorar = só o que está lá; Manter Ambos = os dois
    if let Some(e) = todos.filter(|_| respostas.iter().all(|r| Some(*r) == todos)) {
        let (a, b) = lados(e);
        marcar(&caixas[0].e, a);
        marcar(&caixas[1].e, b);
    }
    for (k, e) in respostas.iter().enumerate() {
        let (a, b) = lados(*e);
        marcar(&caixas[2 + 2 * k].e, a);
        marcar(&caixas[3 + 2 * k].e, b);
    }
    std::thread::sleep(Duration::from_millis(60));
    let ok = aperta(&continuar.e);
    log!("conflito: \"Conflitos de Arquivo\" respondido ({pares} arquivo(s), continuar {})", if ok { "ok" } else { "falhou" });
    std::thread::sleep(Duration::from_millis(1500));
    if IsWindow(h).as_bool() && IsWindowVisible(h).as_bool() {
        semwin::devolve(h); // o Windows pediu mais alguma coisa (nenhum lado marcado...): a dele volta
    }
}
/// enquanto a lista pergunta, a janela de progresso (ainda parada no conflito) continua fora da tela
struct Espera(String);
impl Espera {
    fn nova(chave: &str) -> Self {
        marca_perguntado(chave, true);
        Espera(chave.to_string())
    }
}
impl Drop for Espera {
    fn drop(&mut self) {
        marca_perguntado(&self.0, false);
    }
}
fn lados(e: Escolha) -> (bool, bool) {
    match e {
        Escolha::Substituir => (true, false),
        Escolha::Ignorar => (false, true),
        _ => (true, true),
    }
}
/// o "Copiar Arquivo"/"Mover Arquivo" antigo (pastas zip): Copiar e Substituir, Não copiar, Copiar mas manter os dois
unsafe fn copiar_arquivo(h: HWND, els: &[El], substituir: &El, ambos: &El) {
    let nao = els.iter().find(|e| (e.tipo == UIA_ButtonControlTypeId || e.tipo == UIA_HyperlinkControlTypeId) && eh_nao(&e.nome));
    let marca = els.iter().find(|e| e.tipo == UIA_CheckBoxControlTypeId);
    let resto = marca.filter(|m| m.nome.chars().any(|c| c.is_ascii_digit())).map(|m| quantos(&m.nome)).unwrap_or(0);
    let nome = els.iter().filter(|e| e.tipo == UIA_TextControlTypeId).find_map(|e| nome_entre_aspas(&e.nome)).unwrap_or_default();
    let mover = eh_mover(&substituir.nome);
    if semwin::tira_da_tela(h).is_none() {
        return;
    }
    let Some((e, todos)) = pergunta_da_thread(h, nome.clone(), mover, resto) else {
        semwin::devolve(h);
        return;
    };
    if !IsWindow(h).as_bool() {
        return;
    }
    if let Some(m) = marca {
        marcar(&m.e, todos);
    }
    let ok = match e {
        Escolha::Substituir => aperta(&substituir.e),
        Escolha::Ambos => aperta(&ambos.e),
        Escolha::Ignorar => nao.is_some_and(|n| aperta(&n.e)),
        Escolha::Parar => PostMessageW(h, WM_COMMAND, WPARAM(IDCANCEL.0 as usize), LPARAM(0)).is_ok(),
    };
    log!("conflito: \"Copiar Arquivo\" \"{nome}\" -> {e:?} ({})", if ok { "ok" } else { "falhou" });
    if !ok {
        semwin::devolve(h);
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    #[test]
    fn plano_e_janela() {
        assert!(!tem_plano(1));
        guarda_plano(1, Plano { todos: Some(Escolha::Ambos), mover: false, win: 0, tile: String::new(), chave: String::new() });
        assert!(tem_plano(1) && !tem_plano(2));
        assert!(pega_plano(1).is_some_and(|p| p.todos == Some(Escolha::Ambos)));
        assert!(!tem_plano(1));
        assert!(eh_conflitos(["eltHeader", "eltTileSourceCheckbox"].into_iter()));
        assert!(!eh_conflitos(["MainInstruction", "CommandButton_1"].into_iter()));
    }
    #[test]
    fn frases() {
        assert_eq!(nome_entre_aspas("The destination already has a file named \"a.txt\""), Some("a.txt".into()));
        assert_eq!(nome_entre_aspas("O destino já tem um arquivo chamado “b.png”"), Some("b.png".into()));
        assert_eq!(quantos("The destination has 3 files with the same names"), 3);
        assert_eq!(quantos("The destination already has a file named \"a 2.txt\""), 1);
        assert_eq!(quantos("Im Ziel sind 3 Dateien mit dem gleichen Namen vorhanden."), 3);
        assert_eq!(quantos("1.234 Dateikonflikte"), 1234);
        assert_eq!(quantos("O destino tem 1\u{a0}234 arquivos"), 1234);
        assert!(eh_continuar("Continue") && eh_continuar("&Continuar"));
        assert!(eh_substituir("Copy and Replace") && eh_ambos("Copy, but keep both files") && eh_nao("Don't copy"));
    }
}
