//! Telas: o que vinha do Configurações do Windows (Sistema > Tela): escala (DisplayConfig, os pedidos -3/-4 que o
//! próprio Configurações usa), HDR (cor avançada), Night Shift (Luz noturna, o estado no CloudStore) e rotação.
#![allow(dead_code)]

use comum::windows::core::*;
use comum::windows::Win32::Devices::Display::*;
use comum::windows::Win32::Foundation::*;
use comum::windows::Win32::Graphics::Gdi::*;
use comum::windows::Win32::System::Registry::HKEY_CURRENT_USER;
use comum::*;

use crate::modelo::*;
use crate::paginas::*;
use crate::w_comum as wc;
use crate::{rebuild, set_setting, setting};

/// os caminhos ativos (adaptador, fonte, adaptador, alvo), a principal (a que está em (0,0)) primeiro
fn caminhos() -> Vec<(LUID, u32, LUID, u32)> {
    let mut r = Vec::new();
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return r;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
            return r;
        }
        paths.truncate(np as usize);
        for p in &paths {
            let mi = p.sourceInfo.Anonymous.modeInfoIdx as usize;
            let em_zero = modes.get(mi).map(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE && m.Anonymous.sourceMode.position.x == 0 && m.Anonymous.sourceMode.position.y == 0).unwrap_or(false);
            let v = (p.sourceInfo.adapterId, p.sourceInfo.id, p.targetInfo.adapterId, p.targetInfo.id);
            if em_zero {
                r.insert(0, v);
            } else {
                r.push(v);
            }
        }
    }
    r
}
/// a tela escolhida no popup "Tela" (com mais de um monitor); 0 = a principal
static TELA: Global<usize> = Global::new(0);
fn principal() -> Option<(LUID, u32, LUID, u32)> {
    let c = caminhos();
    c.get(*TELA.get()).or(c.first()).copied()
}
/// o nome do monitor (EDID) de um caminho
fn nome_monitor(ad: LUID, id: u32) -> String {
    unsafe {
        let mut t = DISPLAYCONFIG_TARGET_DEVICE_NAME { header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32, adapterId: ad, id }, ..Default::default() };
        if DisplayConfigGetDeviceInfo(&mut t.header) == 0 {
            let n = from_w(&t.monitorFriendlyDeviceName);
            if !n.is_empty() {
                return n;
            }
        }
    }
    tr("Tela")
}
/// o nome GDI (\.\DISPLAY1) da fonte escolhida, para a rotação
fn gdi_escolhida() -> Vec<u16> {
    let Some((ad, id, _, _)) = principal() else { return Vec::new() };
    unsafe {
        let mut s = DISPLAYCONFIG_SOURCE_DEVICE_NAME { header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32, adapterId: ad, id }, ..Default::default() };
        if DisplayConfigGetDeviceInfo(&mut s.header) == 0 {
            return s.viewGdiDeviceName.to_vec();
        }
    }
    Vec::new()
}

// ---- escala
pub const ESCALAS: [i32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];
#[repr(C)]
struct DpiGet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min_rel: i32,
    cur_rel: i32,
    max_rel: i32,
}
#[repr(C)]
struct DpiSet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    rel: i32,
}
/// (índice atual, índice recomendado, índice máximo) em ESCALAS
pub fn escala() -> Option<(usize, usize, usize)> {
    let (ad, id, _, _) = principal()?;
    unsafe {
        let mut g = DpiGet { header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-3), size: std::mem::size_of::<DpiGet>() as u32, adapterId: ad, id }, min_rel: 0, cur_rel: 0, max_rel: 0 };
        if DisplayConfigGetDeviceInfo(&mut g.header) != 0 {
            return None;
        }
        let rec = g.min_rel.unsigned_abs() as i32;
        let cur = (rec + g.cur_rel).clamp(0, ESCALAS.len() as i32 - 1);
        let max = (rec + g.max_rel).clamp(0, ESCALAS.len() as i32 - 1);
        Some((cur as usize, rec as usize, max as usize))
    }
}
pub fn set_escala(idx: usize) -> bool {
    let Some((ad, id, _, _)) = principal() else { return false };
    let Some((_, rec, max)) = escala() else { return false };
    let idx = idx.min(max);
    unsafe {
        let s = DpiSet { header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-4), size: std::mem::size_of::<DpiSet>() as u32, adapterId: ad, id }, rel: idx as i32 - rec as i32 };
        DisplayConfigSetDeviceInfo(&s.header) == 0
    }
}

// ---- HDR
/// (aceita HDR, ligado)
pub fn hdr() -> Option<(bool, bool)> {
    let (_, _, ad, id) = principal()?;
    unsafe {
        let mut g = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO { header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, size: std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32, adapterId: ad, id }, ..Default::default() };
        if DisplayConfigGetDeviceInfo(&mut g.header) != 0 {
            return None;
        }
        let v = g.Anonymous.value;
        Some((v & 1 != 0 && v & 8 == 0, v & 2 != 0))
    }
}
pub fn set_hdr(on: bool) -> bool {
    let Some((_, _, ad, id)) = principal() else { return false };
    unsafe {
        let mut s = DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE { header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE, size: std::mem::size_of::<DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE>() as u32, adapterId: ad, id }, ..Default::default() };
        s.Anonymous.value = on as u32;
        DisplayConfigSetDeviceInfo(&s.header) == 0
    }
}

// ---- Night Shift (Luz noturna do Windows)
pub const NL_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\CloudStore\\Store\\DefaultAccount\\Current\\default$windows.data.bluelightreduction.bluelightreductionstate\\windows.data.bluelightreduction.bluelightreductionstate";
/// o blob do CloudStore: cabeçalho, o carimbo em segundos (bytes 10 a 14, varint), o tamanho do bloco interno (byte 18)
/// e o bloco: 43 42 01 00, "10 00" só quando está ligada, "D0 0A 02" depois de alguém mudar à mão, "C6 14" + a hora
/// (FILETIME, varint de 9 bytes) e 00. Devolve se está ligada e onde começa a hora
fn nl_ler(d: &[u8]) -> Option<(bool, usize)> {
    if d.len() < 23 || d[..2] != [0x43, 0x42] || d[9] != 0x06 || d[15..18] != [0x2A, 0x2B, 0x0E] || d[19..23] != [0x43, 0x42, 1, 0] {
        return None;
    }
    let ligada = d[23..].starts_with(&[0x10, 0x00]);
    let mut p = if ligada { 25 } else { 23 };
    if d[p..].starts_with(&[0xD0, 0x0A, 0x02]) {
        p += 3;
    }
    (d[p..].starts_with(&[0xC6, 0x14]) && d.len() > p + 11 && 19 + d[18] as usize == p + 12).then_some((ligada, p + 2))
}
fn varint(mut v: u64, saida: &mut [u8]) {
    let fim = saida.len() - 1;
    for (k, b) in saida.iter_mut().enumerate() {
        *b = (v & 0x7F) as u8 | if k < fim { 0x80 } else { 0 };
        v >>= 7;
    }
}
/// O Windows ignora um carimbo que não seja maior que o anterior: duas mudanças no mesmo segundo fazem ele andar 1
fn nl_carimbar(d: &mut [u8], agora: std::time::Duration) {
    let antes = d[10..15].iter().rev().fold(0u64, |t, b| t << 7 | (b & 0x7F) as u64);
    varint(agora.as_secs().max(antes + 1), &mut d[10..15]);
}
/// o que o Configurações grava ao ligar ou desligar à mão
fn nl_mudar(d: &[u8], on: bool, agora: std::time::Duration) -> Option<Vec<u8>> {
    let (_, hora) = nl_ler(d)?;
    let mut n = d[..23].to_vec();
    nl_carimbar(&mut n, agora);
    n.extend_from_slice(if on { &[0x10, 0x00, 0xD0, 0x0A, 0x02, 0xC6, 0x14] } else { &[0xD0, 0x0A, 0x02, 0xC6, 0x14] });
    let mut ft = [0u8; 9];
    varint(agora.as_nanos() as u64 / 100 + 116_444_736_000_000_000, &mut ft);
    n.extend_from_slice(&ft);
    n[18] = (n.len() + 1 - 19) as u8;
    n.extend_from_slice(&d[hora + 9..]);
    Some(n)
}
pub fn luz_noturna() -> Option<bool> {
    nl_ler(&wc::binary(HKEY_CURRENT_USER, NL_KEY, "Data")?).map(|x| x.0)
}
pub fn set_luz_noturna(on: bool) -> bool {
    let agora = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let novo = wc::binary(HKEY_CURRENT_USER, NL_KEY, "Data").and_then(|d| nl_mudar(&d, on, agora));
    novo.is_some_and(|d| wc::set_binary(HKEY_CURRENT_USER, NL_KEY, "Data", &d))
}

// ---- rotação
fn dm_atual() -> (Vec<u16>, DEVMODEW) {
    let mut nome = gdi_escolhida();
    unsafe {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        let mut k = 0;
        while nome.is_empty() && EnumDisplayDevicesW(PCWSTR::null(), k, &mut dd, 0).as_bool() {
            k += 1;
            if dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0 {
                nome = dd.DeviceName.to_vec();
                break;
            }
        }
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let p = if nome.is_empty() { PCWSTR::null() } else { PCWSTR(nome.as_ptr()) };
        let _ = EnumDisplaySettingsW(p, ENUM_CURRENT_SETTINGS, &mut dm);
        (nome, dm)
    }
}
/// 0 normal, 1 90°, 2 180°, 3 270°
pub fn rotacao() -> i32 {
    let (_, dm) = dm_atual();
    unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 as i32 }
}
pub fn set_rotacao(r: i32) -> bool {
    let (nome, mut dm) = dm_atual();
    unsafe {
        let cur = dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 as i32;
        if cur == r {
            return true;
        }
        if (cur % 2) != (r % 2) {
            std::mem::swap(&mut dm.dmPelsWidth, &mut dm.dmPelsHeight);
        }
        dm.Anonymous1.Anonymous2.dmDisplayOrientation = DEVMODE_DISPLAY_ORIENTATION(r as u32);
        dm.dmFields = DM_DISPLAYORIENTATION | DM_PELSWIDTH | DM_PELSHEIGHT;
        let p = if nome.is_empty() { PCWSTR::null() } else { PCWSTR(nome.as_ptr()) };
        ChangeDisplaySettingsExW(p, Some(&dm), None, CDS_UPDATEREGISTRY, None) == DISP_CHANGE_SUCCESSFUL
    }
}

/// as linhas da página Telas para a tela escolhida no cabeçalho (o nome GDI, \.\DISPLAY1): a escala, a rotação e o
/// HDR seguem a mesma tela que a resolução, sem o popup "Tela" à parte
pub fn linhas_da_tela(gdi: &str) -> Vec<Group> {
    let cs = caminhos();
    *TELA.get() = 0;
    for (i, c) in cs.iter().enumerate() {
        unsafe {
            let mut s = DISPLAYCONFIG_SOURCE_DEVICE_NAME { header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32, adapterId: c.0, id: c.1 }, ..Default::default() };
            if DisplayConfigGetDeviceInfo(&mut s.header) == 0 && from_w(&s.viewGdiDeviceName).eq_ignore_ascii_case(gdi) {
                *TELA.get() = i;
                break;
            }
        }
    }
    linhas_com(false)
}
/// as linhas novas da página Telas (embaixo da resolução e do brilho)
pub fn linhas() -> Vec<Group> {
    linhas_com(true)
}
fn linhas_com(com_popup: bool) -> Vec<Group> {
    let mut gs = Vec::new();
    let mut rows = Vec::new();
    let cs = caminhos();
    if com_popup && cs.len() > 1 {
        // mais de um monitor: a escala, a rotação, o HDR valem para a tela escolhida aqui
        let nomes: Vec<String> = cs.iter().enumerate().map(|(i, c)| format!("{}{}", nome_monitor(c.2, c.3), if i == 0 { tr(" (principal)") } else { String::new() })).collect();
        let mut t = popup_v("Tela", nomes, || *TELA.get() as i32, |i| {
            *TELA.get() = i.max(0) as usize;
            rebuild();
        });
        t.literal_value = true;
        rows.push(t);
    }
    if let Some((_, rec, max)) = escala() {
        let opts: Vec<String> = ESCALAS[..=max].iter().enumerate().map(|(i, v)| if i == rec { cf!(tr("%d%% (recomendado)"), *v) } else { format!("{v}%") }).collect();
        rows.push(popup_v("Escala", opts, || escala().map(|x| x.0 as i32).unwrap_or(0), |i| {
            set_escala(i.max(0) as usize);
            rebuild();
        }));
    }
    rows.push(popup("Rotação", &["Padrão", "90°", "180°", "270°"], rotacao, |i| {
        let antes = rotacao();
        if i == antes || !wc::confirma("Girar a tela?", "A imagem da tela vai girar. Se não der para usar a tela assim, espere ou aperte Enter: a rotação anterior volta.") {
            rebuild();
            return;
        }
        if set_rotacao(i) && !wc::confirma("Manter esta rotação?", "Escolha Sim para manter a tela girada. Não (ou Enter) volta a rotação anterior.") {
            set_rotacao(antes);
        }
        rebuild();
    }));
    gs.push(g0(rows));
    let mut cor = Vec::new();
    if let Some((aceita, _)) = hdr() {
        if aceita {
            cor.push(toggle("Alto Alcance Dinâmico (HDR)", || hdr().map(|x| x.1).unwrap_or(false), |on| {
                set_hdr(on);
                rebuild();
            }, "Mostra mais brilho e cores em vídeos, jogos e apps com HDR."));
        }
    }
    if luz_noturna().is_some() {
        cor.push(toggle("Night Shift", || luz_noturna().unwrap_or(false), |on| {
            set_luz_noturna(on); // o clique já refaz a página
        }, "Cores mais quentes na tela para diminuir a luz azul à noite."));
        cor.push(wc::so_windows("Agendar e intensidade do Night Shift", "ms-settings:nightlight", ""));
    }
    if !cor.is_empty() {
        gs.push(g(cor, "Cor", ""));
    }
    gs.push(g(vec![
        wc::so_windows("Várias telas e organização", "ms-settings:display", "Duplicar, estender ou organizar as telas"),
        link_subpagina("Gráficos", "Gráficos", graficos, 0xE7F4, C_GRAY),
        wc::so_windows("Perfil de cor", "ms-settings:display-advanced", "Informações da tela e perfil de cor"),
    ], "Avançado", ""));
    let _ = (setting, set_setting);
    gs
}

// ---- Gráficos: a placa de vídeo de cada app (HKCU\Software\Microsoft\DirectX\UserGpuPreferences, "GpuPreference=N;")
const GPU: &str = "Software\\Microsoft\\DirectX\\UserGpuPreferences";
fn gpu_valores() -> Vec<(String, String)> {
    use comum::windows::Win32::System::Registry::*;
    let mut r = Vec::new();
    unsafe {
        let mut h = HKEY::default();
        let k = wz(GPU);
        if RegOpenKeyExW(HKEY_CURRENT_USER, pc(&k), 0, KEY_READ, &mut h).is_err() {
            return r;
        }
        let mut i = 0;
        loop {
            let mut nome = [0u16; 1024];
            let mut nn = nome.len() as u32;
            let mut dado = [0u16; 512];
            let mut nd = (dado.len() * 2) as u32;
            let mut tipo = 0u32;
            if RegEnumValueW(h, i, PWSTR(nome.as_mut_ptr()), &mut nn, None, Some(&mut tipo), Some(dado.as_mut_ptr() as *mut u8), Some(&mut nd)).is_err() {
                break;
            }
            i += 1;
            if tipo == REG_SZ.0 {
                r.push((String::from_utf16_lossy(&nome[..nn as usize]), from_w(&dado)));
            }
        }
        let _ = RegCloseKey(h);
    }
    r
}
/// 0 deixar o Windows decidir, 1 economia de energia, 2 alto desempenho
fn gpu_pref(dado: &str) -> i32 {
    dado.split(';').find_map(|p| p.trim().strip_prefix("GpuPreference=")).and_then(|v| v.parse().ok()).unwrap_or(0)
}
fn set_gpu_pref(exe: &str, v: i32) {
    let atual = gpu_valores().into_iter().find(|(n, _)| n.eq_ignore_ascii_case(exe)).map(|x| x.1).unwrap_or_default();
    let mut partes: Vec<String> = atual.split(';').map(|p| p.trim().to_string()).filter(|p| !p.is_empty() && !p.starts_with("GpuPreference=")).collect();
    partes.insert(0, format!("GpuPreference={v}"));
    wc::set_sz(comum::windows::Win32::System::Registry::HKEY_CURRENT_USER, GPU, exe, &format!("{};", partes.join(";")));
}
fn escolhe_exe() -> Option<String> {
    use comum::windows::Win32::System::Com::*;
    use comum::windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use comum::windows::Win32::UI::Shell::*;
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let (n, f) = (wz(&tr("Aplicativos")), wz("*.exe"));
        let _ = d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: pc(&n), pszSpec: pc(&f) }]);
        d.Show(crate::window()).ok()?;
        let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = from_w(p.as_wide());
        CoTaskMemFree(Some(p.0 as *const std::ffi::c_void));
        Some(s)
    }
}
pub fn graficos() -> Page {
    let mut p = Page::default();
    const OPC: [&str; 3] = ["Deixar o Windows decidir", "Economia de energia", "Alto desempenho"];
    let mut gr = g(vec![], "Placa de vídeo por aplicativo", "Alto desempenho usa a placa de vídeo dedicada, quando houver. Vale na próxima vez que o app abrir.");
    let mut lista = gpu_valores();
    lista.sort_by_key(|(n, _)| crate::w_comum::nome_exe(n).to_lowercase());
    for (exe, _) in lista {
        let (e1, e2) = (exe.clone(), exe.clone());
        let mut r = popup(&crate::w_comum::nome_exe(&exe), &OPC, move || gpu_valores().into_iter().find(|(n, _)| *n == e1).map(|x| gpu_pref(&x.1)).unwrap_or(0), move |i| {
            set_gpu_pref(&e2, i.clamp(0, 2));
            rebuild();
        });
        r.detail = String::new(); // o Mac mostra só o nome (o caminho inteiro estourava a linha)
        r.literal_value = true;
        gr.rows.push(r);
    }
    if gr.rows.is_empty() {
        gr.rows.push(note("Nenhum aplicativo com preferência."));
    }
    gr.rows.push(button("Adicionar um aplicativo", "Escolher…", || {
        if let Some(exe) = escolhe_exe() {
            set_gpu_pref(&exe, 2);
            rebuild();
        }
    }, ""));
    p.groups.push(gr);
    p.groups.push(g0(vec![wc::so_windows("HDR automático e jogos em janela", "ms-settings:display-advancedgraphics", "Otimizações para jogos em janela, HDR automático e a placa padrão")]));
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn blob(campos: &[u8]) -> Vec<u8> {
        let mut d = vec![0x43, 0x42, 1, 0, 0x0A, 2, 1, 0, 0x2A, 6, 0xE9, 0x98, 0xC9, 0xD9, 6, 0x2A, 0x2B, 0x0E, 0, 0x43, 0x42, 1, 0];
        d.extend_from_slice(campos);
        d.extend_from_slice(&[0xC6, 0x14, 0x90, 0xE4, 0xD8, 0xAE, 0x94, 0xD8, 0xE5, 0xEE, 1, 0]);
        d[18] = (d.len() - 19) as u8;
        d.extend_from_slice(&[0, 0, 0]);
        d
    }

    #[test]
    fn night_shift_lido_e_mudado_em_todas_as_formas() {
        let formas: [(&[u8], bool); 4] = [(&[], false), (&[0xD0, 0x0A, 2], false), (&[0x10, 0], true), (&[0x10, 0, 0xD0, 0x0A, 2], true)];
        for (campos, ligada) in formas {
            let d = blob(campos);
            assert_eq!(nl_ler(&d).map(|x| x.0), Some(ligada));
            for on in [true, false] {
                let n = nl_mudar(&d, on, Duration::from_secs(1_798_458_500)).unwrap();
                assert_eq!(nl_ler(&n).map(|x| x.0), Some(on));
                // os mesmos campos que o Configurações do Windows grava
                assert_eq!(n[18], if on { 0x15 } else { 0x13 });
                assert_eq!(n.len(), if on { 43 } else { 41 });
            }
            assert!((0..d.len() - 3).all(|k| nl_ler(&d[..k]).is_none()));
        }
        assert!(nl_ler(&blob(&[0xCA, 0x14, 0])).is_none());
    }

    #[test]
    fn night_shift_no_mesmo_segundo_o_carimbo_sempre_cresce() {
        let carimbo = |d: &[u8]| d[10..15].iter().rev().fold(0u64, |t, b| t << 7 | (b & 0x7F) as u64);
        let mut d = blob(&[]);
        let agora = Duration::from_secs(carimbo(&d));
        for k in 0..200 {
            let n = nl_mudar(&d, k % 2 == 0, agora).unwrap();
            assert_eq!(carimbo(&n), carimbo(&d) + 1);
            d = n;
        }
    }
}
