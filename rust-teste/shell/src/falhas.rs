//! "X fechou inesperadamente." no lugar do "X parou de funcionar" do Windows (crash_mac, padrão ligado; pedido de
//! 18/12/2026). O sem_windows.rs grava Windows Error Reporting\DontShowUI=1 (só HKCU), e o Windows não mostra mais a
//! janela dele. O Windows continua rodando o WerFault.exe para cada programa que cai ("WerFault.exe -u -p <pid> -s
//! <n>"): uma thread olha a lista de PIDs (a cada 1,5 s, só com o ajuste ligado) e só pergunta o nome dos processos
//! novos: um retrato do toolhelp com centenas de processos custava ~40 ms por volta. Lê a linha de comando de cada
//! WerFault novo e acha o processo que caiu (ainda vivo enquanto o WerFault o examina). Só programas com
//! janela visível (um serviço ou um ajudante de fundo que cai não incomoda ninguém, como no Mac). O alerta do Mac
//! (alertas::escolher) tem Reabrir (o botão azul: abre o .exe de novo), Ignorar e Relatar… (o relatório do Windows,
//! Report.wer, no nosso TextEdit; sem ele, um aviso).
//! Reserva: o evento 1000 ("Application Error") do log Aplicativo, por assinatura (EvtSubscribe, só com o ajuste
//! ligado). Pega a falha quando o WerFault não roda ou some antes da volta da lista; aí o processo já morreu, então
//! vale o .exe de interface gráfica (subsistema do PE = 2) no lugar da janela visível. O mesmo pid só é visto uma vez
//! pelos dois caminhos (CONSIDERADOS).
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use comum::windows::core::*;
use comum::windows::Win32::Foundation::*;
use comum::windows::Win32::System::EventLog::*;
use comum::windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use comum::windows::Win32::System::Threading::*;
use comum::windows::Win32::UI::WindowsAndMessaging::*;
use comum::*;

use crate::{alertas, apps, janelas, log, sem_windows, shell};

static RODANDO: AtomicBool = AtomicBool::new(false);
/// a assinatura do evento 1000 (0 = nenhuma)
static ASSINATURA: AtomicIsize = AtomicIsize::new(0);
/// pids de falhas já vistas (pelo WerFault ou pelo evento), por um minuto: um alerta só por falha
static CONSIDERADOS: Mutex<Vec<(u32, Instant)>> = Mutex::new(Vec::new());

/// true na primeira vez que este pid aparece (e o marca)
fn primeira_vez(pid: u32) -> bool {
    let mut v = CONSIDERADOS.lock().unwrap_or_else(|e| e.into_inner());
    v.retain(|(_, t)| t.elapsed().as_secs() < 60);
    if v.iter().any(|(p, _)| *p == pid) {
        return false;
    }
    v.push((pid, Instant::now()));
    true
}

/// a linha de comando de outro processo (NtQueryInformationProcess, ProcessCommandLineInformation = 60)
fn linha_de_comando(pid: u32) -> Option<String> {
    type Nqip = unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;
    unsafe {
        let nt = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let f: Nqip = std::mem::transmute(GetProcAddress(nt, s!("NtQueryInformationProcess"))?);
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u8; 4096];
        let mut n = 0u32;
        let st = f(p, 60, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut n);
        let _ = CloseHandle(p);
        if st < 0 {
            return None;
        }
        // UNICODE_STRING { Length: u16, MaximumLength: u16, Buffer: *u16 } seguido do texto, no mesmo buffer
        let len = u16::from_ne_bytes([buf[0], buf[1]]) as usize / 2;
        let ptr = *(buf.as_ptr().add(8) as *const *const u16);
        if ptr.is_null() || len == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)))
    }
}
/// o pid depois do "-p" (WerFault de uma falha; o de um app travado usa /h e fica de fora)
pub fn pid_da_falha(cmd: &str) -> Option<u32> {
    let partes: Vec<&str> = cmd.split_whitespace().collect();
    if partes.iter().any(|p| p.eq_ignore_ascii_case("/h") || p.eq_ignore_ascii_case("-h")) {
        return None;
    }
    let i = partes.iter().position(|p| p.eq_ignore_ascii_case("-p"))?;
    partes.get(i + 1)?.parse().ok().filter(|&p| p != 0)
}
fn tem_janela_visivel(pid: u32) -> bool {
    struct B {
        pid: u32,
        achou: bool,
    }
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        let b = &mut *(l.0 as *mut B);
        let mut p = 0u32;
        GetWindowThreadProcessId(h, Some(&mut p));
        if p == b.pid && IsWindowVisible(h).as_bool() && GetWindow(h, GW_OWNER).unwrap_or_default().0.is_null() {
            b.achou = true;
            return FALSE;
        }
        TRUE
    }
    let mut b = B { pid, achou: false };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut b as *mut B as isize));
    }
    b.achou
}
/// os que estão em `agora` e não estavam em `antes` (as duas em ordem crescente)
fn pids_novos(antes: &[u32], agora: &[u32]) -> Vec<u32> {
    agora.iter().copied().filter(|p| antes.binary_search(p).is_err()).collect()
}
fn e_werfault(exe: &str) -> bool {
    exe.rsplit('\\').next().is_some_and(|n| n.eq_ignore_ascii_case("WerFault.exe"))
}
/// how long "Report…" waits for the report: Windows writes it about 3 s after the crash, and the alert is on screen before
const ESPERA_RELATORIO: std::time::Duration = std::time::Duration::from_secs(10);
/// the text of a Report.wer (UTF-16 with BOM)
fn texto_do_wer(b: &[u8]) -> Option<String> {
    let b = b.strip_prefix(&[0xFF, 0xFE])?;
    Some(String::from_utf16_lossy(&b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()))
}
/// true when the report is about this .exe. Asked to the report itself: the name of its folder is cut at 16 characters
/// and has the package, not the .exe, for a Store app
fn relatorio_e_de(texto: &str, exe: &str) -> bool {
    texto.lines().find_map(|l| l.strip_prefix("AppPath=")).is_some_and(|p| p.trim().to_lowercase() == exe.to_lowercase())
}
/// without the line of Windows' internal feature flags: tens of thousands of digits above everything that matters
fn relatorio_legivel(texto: &str) -> String {
    texto.lines().filter(|l| !l.starts_with("FeatureStaging=")).flat_map(|l| [l, "\r\n"]).collect()
}
/// where Windows keeps the reports: the folder of the user and the one of the PC (most of them end up in this one)
fn pastas_de_relatorios() -> Vec<std::path::PathBuf> {
    ["LOCALAPPDATA", "ProgramData"].iter().filter_map(std::env::var_os).map(|d| std::path::PathBuf::from(d).join("Microsoft\\Windows\\WER")).collect()
}
/// the text of the newest crash report of this .exe written since `desde`
fn relatorio(pastas: &[std::path::PathBuf], exe: &str, desde: SystemTime) -> Option<String> {
    let mut achados: Vec<(SystemTime, std::path::PathBuf)> = Vec::new();
    for sub in pastas.iter().flat_map(|p| [p.join("ReportQueue"), p.join("ReportArchive")]) {
        let Ok(rd) = std::fs::read_dir(sub) else { continue };
        for e in rd.flatten().filter(|e| e.file_name().to_string_lossy().to_lowercase().starts_with("appcrash_")) {
            let wer = e.path().join("Report.wer");
            let Ok(t) = std::fs::metadata(&wer).and_then(|m| m.modified()) else { continue };
            if t >= desde {
                achados.push((t, wer));
            }
        }
    }
    achados.sort_by(|a, b| b.0.cmp(&a.0));
    achados.iter().filter_map(|(_, p)| texto_do_wer(&std::fs::read(p).ok()?)).find(|t| relatorio_e_de(t, exe))
}
/// "Report…": opens the report in our TextEdit as soon as Windows has written it; without one, says so
fn relatar(exe: String, nome: String, desde: SystemTime) {
    std::thread::spawn(move || {
        let ate = Instant::now() + ESPERA_RELATORIO;
        let texto = loop {
            let t = relatorio(&pastas_de_relatorios(), &exe, desde);
            if t.is_some() || Instant::now() >= ate {
                break t;
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        };
        let base = exe.rsplit(['\\', '/']).next().unwrap_or("");
        let arq = std::env::temp_dir().join(format!("{base} - Report.txt"));
        let pronto = texto.is_some_and(|t| std::fs::write(&arq, format!("\u{feff}{}", relatorio_legivel(&t))).is_ok());
        shell::na_interface(Box::new(move || {
            if pronto {
                shell::abrir(Some("open"), &format!("{}\\{}", shell::dir(), nomes::EXE_TEXTEDIT), &format!("\"{}\"", arq.display()), "", SW_SHOWNORMAL);
                return;
            }
            log!("falhas: sem relatório do Windows para {exe}");
            if !alertas::aberto() {
                alertas::informar(&tr("{app} fechou inesperadamente.").replace("{app}", &nome), &tr("O Windows não criou um relatório para esta falha."), &exe);
            }
        }));
    });
}
fn alerta(exe: String, nome: String, desde: SystemTime) {
    let titulo = tr("{app} fechou inesperadamente.").replace("{app}", &nome);
    let texto = tr("Clique em Reabrir para abrir o aplicativo de novo. Clique em Relatar para ver os detalhes.");
    let (exe2, nome2) = (exe.clone(), nome.clone());
    let ok = alertas::escolher(
        &titulo,
        &texto,
        &tr("Reabrir"),
        &tr("Ignorar"),
        &tr("Relatar…"),
        Box::new(move |r| match r {
            1 => {
                log!("falhas: reabrindo {exe2}");
                shell::abrir(Some("open"), &exe2, "", "", SW_SHOWNORMAL);
            }
            2 => relatar(exe2, nome2, desde),
            _ => {}
        }),
        &exe,
    );
    if !ok {
        log!("falhas: {nome} caiu, mas já havia um alerta na tela");
    }
}
fn vigia() {
    let meu = std::process::id();
    let mut vistos = janelas::pids_abertos().unwrap_or_default(); // os de antes de o Shell abrir não contam
    while sem_windows::crash_ligado() && !shell::foto() {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let Some(agora) = janelas::pids_abertos() else { continue };
        let novos = pids_novos(&vistos, &agora);
        vistos = agora;
        for wf in novos.into_iter().filter(|&p| e_werfault(&apps::exe_of_pid(p))) {
            let Some(cmd) = linha_de_comando(wf) else { continue };
            let Some(pid) = pid_da_falha(&cmd) else { continue };
            if pid == meu || !primeira_vez(pid) {
                continue;
            }
            let exe = apps::exe_of_pid(pid);
            if !tem_janela_visivel(pid) {
                log!("falhas: WerFault do pid {pid} ({exe}) sem janela; sem alerta");
                continue;
            }
            avisa(exe, "WerFault");
        }
    }
    RODANDO.store(false, Ordering::SeqCst);
}
/// um programa do WacOS (WacOS*.exe) rodando fora da instalação (%LOCALAPPDATA%\Programs\WacOS): uma build de teste
/// (a pasta de um desenvolvedor, o target do cargo), que não é o que o usuário abriu
pub fn wacos_fora_da_instalacao(exe: &str, localappdata: &str) -> bool {
    let base = exe.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    if !base.starts_with("wacos") || !base.ends_with(".exe") {
        return false;
    }
    let dir = format!("{}\\programs\\wacos\\", localappdata.trim_end_matches(['\\', '/']).replace('/', "\\").to_lowercase());
    !exe.replace('/', "\\").to_lowercase().starts_with(&dir)
}
/// o alerta na thread da interface (menos o Explorador, que volta sozinho, o próprio WerFault e as builds de teste do
/// WacOS fora da instalação)
fn avisa(exe: String, origem: &str) {
    let base = exe.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    if exe.is_empty() || base == "explorer.exe" || base == "werfault.exe" {
        return;
    }
    if wacos_fora_da_instalacao(&exe, &std::env::var("LOCALAPPDATA").unwrap_or_default()) {
        log!("falhas: {exe} caiu ({origem}), mas é do WacOS fora da instalação (build de teste); sem alerta");
        return;
    }
    let nome = apps::exe_name(&exe);
    log!("falhas: {nome} ({exe}) caiu ({origem}); alerta do Mac");
    // a margin: the WerFault is only seen on the next round of the list
    let desde = SystemTime::now() - std::time::Duration::from_secs(5);
    shell::na_interface(Box::new(move || alerta(exe, nome, desde)));
}

// ---------------------------------------------------------------- reserva: o evento 1000 do log Aplicativo

/// o texto de <Data Name='nome'>...</Data> no XML do evento
pub fn dado_do_evento(xml: &str, nome: &str) -> Option<String> {
    for aspas in ['\'', '"'] {
        let abre = format!("<Data Name={aspas}{nome}{aspas}>");
        if let Some(i) = xml.find(&abre) {
            let resto = &xml[i + abre.len()..];
            let f = resto.find("</Data>")?;
            let t = resto[..f].replace("&amp;", "&").replace("&apos;", "'").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">");
            return Some(t.trim().to_string());
        }
    }
    None
}
/// o pid do evento ("0x1a2b" ou decimal)
pub fn pid_do_evento(t: &str) -> Option<u32> {
    let t = t.trim();
    let p = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok()?,
        None => t.parse().ok()?,
    };
    (p != 0).then_some(p)
}
/// o .exe é de interface gráfica? (o processo já morreu: não há janela para olhar)
fn exe_grafico(exe: &str) -> bool {
    use std::io::Read;
    let mut b = Vec::with_capacity(4096);
    let Ok(f) = std::fs::File::open(exe) else { return false };
    if f.take(4096).read_to_end(&mut b).is_err() {
        return false;
    }
    if b.len() < 0x40 || &b[..2] != b"MZ" {
        return false;
    }
    let pe = u32::from_le_bytes([b[0x3C], b[0x3D], b[0x3E], b[0x3F]]) as usize;
    // assinatura PE (4) + cabeçalho COFF (20) + Subsystem na posição 68 do cabeçalho opcional (PE32 e PE32+)
    let at = pe + 24 + 68;
    b.len() >= at + 2 && &b[pe..pe + 4] == b"PE\0\0" && u16::from_le_bytes([b[at], b[at + 1]]) == 2
}
unsafe extern "system" fn no_evento(acao: EVT_SUBSCRIBE_NOTIFY_ACTION, _: *const c_void, ev: EVT_HANDLE) -> u32 {
    if acao != EvtSubscribeActionDeliver || !sem_windows::crash_ligado() {
        return 0;
    }
    let mut usado = 0u32;
    let mut props = 0u32;
    let _ = EvtRender(None, ev, EvtRenderEventXml.0, 0, None, &mut usado, &mut props);
    if usado == 0 || usado > 1 << 20 {
        return 0;
    }
    let mut buf = vec![0u16; (usado as usize + 1) / 2 + 1];
    if EvtRender(None, ev, EvtRenderEventXml.0, (buf.len() * 2) as u32, Some(buf.as_mut_ptr() as *mut c_void), &mut usado, &mut props).is_err() {
        return 0;
    }
    let xml = from_w(&buf);
    let (Some(exe), Some(pid)) = (dado_do_evento(&xml, "AppPath"), dado_do_evento(&xml, "ProcessId").as_deref().and_then(pid_do_evento)) else { return 0 };
    if pid == std::process::id() || !primeira_vez(pid) {
        return 0;
    }
    if !exe_grafico(&exe) {
        log!("falhas: evento 1000 de {exe} (pid {pid}), sem interface gráfica; sem alerta");
        return 0;
    }
    avisa(exe, "evento 1000");
    0
}
fn assina() {
    if ASSINATURA.load(Ordering::SeqCst) != 0 {
        return;
    }
    let q = w!("*[System[Provider[@Name='Application Error'] and (EventID=1000)]]");
    match unsafe { EvtSubscribe(None, None, w!("Application"), q, None, None, Some(no_evento), EvtSubscribeToFutureEvents.0) } {
        Ok(h) => {
            ASSINATURA.store(h.0, Ordering::SeqCst);
            log!("falhas: assinando o evento 1000 do log Aplicativo");
        }
        Err(e) => log!("falhas: sem a assinatura do evento 1000 ({e})"),
    }
}
fn desassina() {
    let h = ASSINATURA.swap(0, Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = EvtClose(EVT_HANDLE(h));
        }
    }
}
/// na partida e quando os ajustes mudam: liga a vigia com crash_mac (ela sai sozinha quando desliga)
pub fn sync() {
    if !sem_windows::crash_ligado() || shell::foto() {
        desassina();
        return;
    }
    assina();
    if !RODANDO.swap(true, Ordering::SeqCst) {
        std::thread::spawn(vigia);
    }
}

#[cfg(test)]
mod testes {
    use super::{dado_do_evento, e_werfault, pid_da_falha, pid_do_evento, pids_novos, relatorio, relatorio_legivel, wacos_fora_da_instalacao};

    /// the report is found by the path inside it, in any of the folders, and never one of before the crash
    #[test]
    fn acha_o_relatorio_da_falha() {
        use std::time::{Duration, SystemTime};
        let raiz = std::env::temp_dir().join(format!("wacos-wer-{}", std::process::id()));
        let (usuario, pc) = (raiz.join("usuario"), raiz.join("pc"));
        let grava = |pasta: &std::path::Path, nome: &str, exe: &str, id: &str| {
            let d = pasta.join("ReportArchive").join(nome);
            std::fs::create_dir_all(&d).unwrap();
            let t = format!("\u{feff}Version=1\r\nFeatureStaging=1;2;3\r\nId={id}\r\nAppPath={exe}\r\n");
            std::fs::write(d.join("Report.wer"), t.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>()).unwrap();
        };
        let longo = "C:\\Apps\\Um programa de nome comprido.exe";
        grava(&pc, "AppCrash_Um programa de n_1", longo, "certo");
        grava(&pc, "AppCrash_Um programa de n_2", "C:\\Apps\\Um programa de nome diferente.exe", "outro");
        grava(&usuario, "AppCrash_loja.App_3", "C:\\Loja\\App.exe", "loja");
        let pastas = [usuario, pc];
        let antes = SystemTime::now() - Duration::from_secs(60);
        let achado = relatorio(&pastas, &longo.to_uppercase(), antes).unwrap();
        assert!(achado.contains("Id=certo"));
        assert_eq!(relatorio_legivel(&achado), format!("Version=1\r\nId=certo\r\nAppPath={longo}\r\n"));
        assert!(relatorio(&pastas, "C:\\Loja\\App.exe", antes).is_some());
        assert!(relatorio(&pastas, "C:\\Apps\\nada.exe", antes).is_none());
        assert!(relatorio(&pastas, longo, SystemTime::now() + Duration::from_secs(60)).is_none());
        let _ = std::fs::remove_dir_all(raiz);
    }

    #[test]
    fn build_de_teste_do_wacos() {
        let la = "C:\\Users\\x\\AppData\\Local";
        assert!(!wacos_fora_da_instalacao("C:\\Users\\x\\AppData\\Local\\Programs\\WacOS\\bin\\WacOSShell.exe", la));
        assert!(!wacos_fora_da_instalacao("c:/users/x/appdata/local/programs/wacos/WacOSFinder.exe", la));
        assert!(wacos_fora_da_instalacao("C:\\Users\\x\\AppData\\Local\\Temp\\scratchpad\\target\\release\\WacOSShell.exe", la));
        assert!(wacos_fora_da_instalacao("C:\\Users\\x\\AppData\\Local\\Programs\\WacOS-teste\\WacOSShell.exe", la));
        assert!(!wacos_fora_da_instalacao("C:\\Program Files\\App\\app.exe", la));
    }

    #[test]
    fn evento_1000() {
        let xml = "<Event><EventData><Data Name='AppName'>app.exe</Data><Data Name='ProcessId'>0x1a2b</Data><Data Name='AppPath'>C:\\Apps\\a &amp; b\\app.exe</Data></EventData></Event>";
        assert_eq!(dado_do_evento(xml, "AppPath").as_deref(), Some("C:\\Apps\\a & b\\app.exe"));
        assert_eq!(dado_do_evento(xml, "ProcessId").as_deref().and_then(pid_do_evento), Some(0x1a2b));
        assert_eq!(pid_do_evento("4242"), Some(4242));
        assert_eq!(pid_do_evento("0x0"), None);
        assert_eq!(dado_do_evento(xml, "Nada"), None);
    }

    #[test]
    fn so_os_processos_novos() {
        assert_eq!(pids_novos(&[4, 8, 100], &[4, 8, 12, 100, 200]), [12, 200]);
        assert!(pids_novos(&[4, 8, 100], &[4, 100]).is_empty());
        // saiu e, numa volta depois, o mesmo PID voltou: conta de novo
        assert_eq!(pids_novos(&[4, 100], &[4, 8, 100]), [8]);
        assert!(e_werfault("C:\\Windows\\SysWOW64\\werfault.exe"));
        assert!(!e_werfault("C:\\Windows\\System32\\WerFaultSecure.exe"));
        assert!(!e_werfault(""));
    }

    /// o caminho inteiro da vigia: um processo aberto agora aparece entre os novos, com o nome certo
    #[test]
    fn acha_um_processo_que_acabou_de_abrir() {
        let antes = crate::janelas::pids_abertos().unwrap();
        let mut filho = std::process::Command::new("ping.exe").args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let novos = pids_novos(&antes, &crate::janelas::pids_abertos().unwrap());
        let exe = crate::apps::exe_of_pid(filho.id()).to_lowercase();
        let _ = filho.kill();
        let _ = filho.wait();
        assert!(novos.contains(&filho.id()));
        assert!(exe.ends_with("\\ping.exe"), "{exe}");
    }

    #[test]
    fn linha_do_werfault() {
        assert_eq!(pid_da_falha("C:\\WINDOWS\\system32\\WerFault.exe -u -p 12345 -s 678"), Some(12345));
        assert_eq!(pid_da_falha("WerFault.exe -u -p 0 -s 1"), None);
        assert_eq!(pid_da_falha("WerFault.exe /h /shared Global\\abc /t 1 /p 99"), None);
        assert_eq!(pid_da_falha("WerFault.exe -k -rq"), None);
    }
}
