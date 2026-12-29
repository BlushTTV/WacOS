//! Perguntas e avisos ao Explorador sem segurar a interface. A barra escondida dele pode ficar segundos sem responder
//! (no início do Shell, quando todos os apps mandam o ícone de novo), e a thread da interface não espera por ela.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, sync_channel, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use comum::windows::Win32::Foundation::*;
use comum::windows::Win32::System::DataExchange::COPYDATASTRUCT;
use comum::windows::Win32::System::Threading::{CreateEventW, SetEvent};
use comum::windows::Win32::UI::Shell::*;
use comum::windows::Win32::UI::WindowsAndMessaging::*;

/// o que o SHQueryUserNotificationState manda à Shell_TrayWnd (com até 7 s de espera)
pub const WM_ESTADO_AVISOS: u32 = 0x04EF;
/// quanto a interface espera por uma resposta que quase sempre vem em menos de 1 ms
const ESPERA: Duration = Duration::from_millis(30);

#[derive(Default)]
struct Respostas {
    pedido: u64,
    feito: u64,
    valor: Option<i32>,
    atrasado: bool,
}
/// Uma pergunta que pode demorar, feita numa thread própria. Quem pergunta espera até ESPERA; se não veio, fica com a
/// última resposta, e ninguém espera de novo enquanto aquela não chegar.
struct Pergunta {
    r: Mutex<Respostas>,
    cv: Condvar,
}
impl Pergunta {
    fn nova(faz: impl Fn() -> Option<i32> + Send + 'static) -> &'static Pergunta {
        let p: &'static Pergunta = Box::leak(Box::new(Pergunta { r: Mutex::default(), cv: Condvar::new() }));
        std::thread::spawn(move || loop {
            let n = {
                let Ok(g) = p.r.lock() else { return };
                let Ok(g) = p.cv.wait_while(g, |r| r.pedido == r.feito) else { return };
                g.pedido
            };
            let valor = faz();
            let Ok(mut g) = p.r.lock() else { return };
            g.valor = valor;
            g.feito = n;
            g.atrasado = false;
            p.cv.notify_all();
        });
        p
    }
    fn valor(&self) -> Option<i32> {
        let mut g = self.r.lock().ok()?;
        if g.pedido == g.feito {
            g.pedido += 1;
            self.cv.notify_all();
        }
        let meu = g.pedido;
        if !g.atrasado {
            let (volta, fim) = self.cv.wait_timeout_while(g, ESPERA, |r| r.feito < meu).ok()?;
            g = volta;
            if fim.timed_out() {
                g.atrasado = true;
            }
        }
        g.valor
    }
}

/// SHQueryUserNotificationState sem a espera de até 7 s na interface. None: o Explorador não respondeu
pub fn estado_avisos() -> Option<QUERY_USER_NOTIFICATION_STATE> {
    static P: OnceLock<&'static Pergunta> = OnceLock::new();
    P.get_or_init(|| {
        Pergunta::nova(|| {
            let ex = crate::tray::explorer_tray();
            let mut r = 0usize;
            // direto à barra do Explorador: a função do Windows acha primeiro a nossa, que é da interface
            let ok = !ex.0.is_null() && unsafe { SendMessageTimeoutW(ex, WM_ESTADO_AVISOS, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, 7000, Some(&mut r)) }.0 != 0;
            ok.then_some(r as i32)
        })
    })
    .valor()
    .map(QUERY_USER_NOTIFICATION_STATE)
}

pub fn aberto() -> bool {
    !crate::tray::explorer_tray().0.is_null()
}

/// Uma cópia do Shell_NotifyIcon (WM_COPYDATA) para a barra do Explorador. O app pode destruir os ícones logo que o
/// Shell_NotifyIcon volta: vão cópias, soltas depois do envio.
struct Aviso {
    de: usize,
    dados: Vec<u8>,
    icones: [HICON; 2],
}
// os HICON são handles da sessão, valem em qualquer thread
unsafe impl Send for Aviso {}
impl Aviso {
    fn novo(de: usize, dados: &[u8], campos: [usize; 2]) -> Aviso {
        let mut a = Aviso { de, dados: dados.to_vec(), icones: [HICON::default(); 2] };
        for (i, c) in campos.into_iter().enumerate() {
            let Some(b) = a.dados.get_mut(c..c + 4) else { continue };
            let h = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            if h != 0 {
                if let Ok(k) = unsafe { CopyIcon(HICON(h as usize as *mut c_void)) } {
                    b.copy_from_slice(&(k.0 as usize as u32).to_le_bytes());
                    a.icones[i] = k;
                }
            }
        }
        a
    }
    fn manda(&self) {
        let ex = crate::tray::explorer_tray();
        // com o Shell saindo os apps mandam os ícones de novo direto ao Explorador: os velhos não entram no meio
        if ex.0.is_null() || !crate::tray::ativa() {
            return;
        }
        let cd = COPYDATASTRUCT { dwData: 1, cbData: self.dados.len() as u32, lpData: self.dados.as_ptr() as *mut c_void };
        // aqui ninguém espera: um Explorador ocupado ainda recebe tudo na ordem; se ele fechar, o envio falha na hora
        unsafe {
            let _ = SendMessageTimeoutW(ex, WM_COPYDATA, WPARAM(self.de), LPARAM(&cd as *const _ as isize), SMTO_BLOCK, 60_000, None);
        }
    }
}
impl Drop for Aviso {
    fn drop(&mut self) {
        for i in self.icones {
            if !i.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(i);
                }
            }
        }
    }
}
/// manda o aviso de um ícone à barra do Explorador, na ordem em que chegou, sem esperar. `campos`: onde estão os HICON
pub fn repassa_icone(de: usize, dados: &[u8], campos: [usize; 2]) {
    static FILA: OnceLock<SyncSender<Aviso>> = OnceLock::new();
    let fila = FILA.get_or_init(|| {
        let (tx, rx) = sync_channel::<Aviso>(512);
        std::thread::spawn(move || rx.into_iter().for_each(|a| a.manda()));
        tx
    });
    let _ = fila.try_send(Aviso::novo(de, dados, campos));
}

struct Resposta {
    pronta: HANDLE,
    valor: Mutex<Option<isize>>,
    desistiu: AtomicBool,
}
// o HANDLE do evento vale em qualquer thread
unsafe impl Send for Resposta {}
unsafe impl Sync for Resposta {}
impl Drop for Resposta {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.pronta);
        }
    }
}
/// Manda a mensagem ao Explorador e espera a resposta até `limite`. Quem espera continua tratando o que as outras
/// janelas lhe mandam (o Explorador pode perguntar algo ao Shell antes de responder), e mesmo assim o limite vale: o do
/// SendMessageTimeout recomeça a cada mensagem que chega, e com o WM_NULL da sentinela a cada 250 ms, 300 ms não
/// acabavam nunca. `entrega`: a mensagem muda algo no Explorador e segue mesmo sem ninguém esperando a resposta
pub unsafe fn repassa(ex: HWND, m: u32, w: WPARAM, l: LPARAM, limite: Duration, entrega: bool) -> Option<isize> {
    if limite.is_zero() && !entrega {
        return None;
    }
    let fim = Instant::now() + limite;
    // o conteúdo do WM_COPYDATA só vale até quem mandou receber a resposta: vai uma cópia
    let copia = (m == WM_COPYDATA && l.0 != 0).then(|| {
        let cd = &*(l.0 as *const COPYDATASTRUCT);
        let dados = if cd.lpData.is_null() { Vec::new() } else { std::slice::from_raw_parts(cd.lpData as *const u8, cd.cbData as usize).to_vec() };
        (cd.dwData, dados)
    });
    let r = Arc::new(Resposta { pronta: CreateEventW(None, true, false, None).ok()?, valor: Mutex::new(None), desistiu: AtomicBool::new(false) });
    let (la, ex, w, l) = (r.clone(), ex.0 as isize, w.0, l.0);
    type Trabalho = Box<dyn FnOnce() + Send>;
    static FILA: OnceLock<Sender<Trabalho>> = OnceLock::new();
    let fila = FILA.get_or_init(|| {
        let (tx, rx) = channel::<Trabalho>();
        std::thread::spawn(move || rx.into_iter().for_each(|f| f()));
        tx
    });
    let mandou = fila.send(Box::new(move || {
        if !entrega && la.desistiu.load(Ordering::Acquire) {
            return;
        }
        let cd = copia.as_ref().map(|(tipo, d)| COPYDATASTRUCT { dwData: *tipo, cbData: d.len() as u32, lpData: if d.is_empty() { std::ptr::null_mut() } else { d.as_ptr() as *mut c_void } });
        let l = cd.as_ref().map_or(l, |c| c as *const _ as isize);
        let mut v = 0usize;
        // uma pergunta que ninguém mais espera não fica no caminho das outras
        let ms = if entrega { 5000 } else { limite.as_millis().max(1) as u32 };
        if SendMessageTimeoutW(HWND(ex as *mut c_void), m, WPARAM(w), LPARAM(l), SMTO_BLOCK, ms, Some(&mut v)).0 != 0 {
            if let Ok(mut g) = la.valor.lock() {
                *g = Some(v as isize);
            }
        }
        let _ = SetEvent(la.pronta);
    }));
    while mandou.is_ok() {
        let falta = fim.saturating_duration_since(Instant::now()).as_millis() as u32;
        let veio = MsgWaitForMultipleObjectsEx(Some(&[r.pronta]), falta, QS_SENDMESSAGE, MWMO_INPUTAVAILABLE);
        if veio == WAIT_OBJECT_0 {
            break;
        }
        if veio.0 != WAIT_OBJECT_0.0 + 1 || falta == 0 {
            r.desistiu.store(true, Ordering::Release);
            break;
        }
        // trata só as mensagens enviadas por outras threads; as da fila ficam para depois
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE);
    }
    let v = *r.valor.lock().ok()?;
    v
}

/// Quanto uma mensagem que precisa da resposta do Explorador pode esperar. As que chegam durante a espera de outra são
/// tratadas dentro dela: cada uma com os seus 300 ms, 8 seguravam a interface por 5 s. Dividem o prazo da primeira.
/// `falhou`: há pouco ele não respondeu, e os apps mandam dezenas de perguntas seguidas (60 esperas de 50 ms já eram
/// 3 s): ninguém espera
pub fn limite(prazo: Option<Instant>, agora: Instant, falhou: bool) -> Duration {
    const CHEIO: Duration = Duration::from_millis(300);
    if falhou {
        return Duration::ZERO;
    }
    prazo.map_or(CHEIO, |p| p.saturating_duration_since(agora).min(CHEIO))
}

#[cfg(test)]
mod testes {
    use super::*;
    use comum::windows::core::w;
    use std::sync::atomic::AtomicI32;

    #[test]
    fn pergunta_rapida_traz_sempre_a_resposta_nova() {
        let n = Arc::new(AtomicI32::new(0));
        let k = n.clone();
        let p = Pergunta::nova(move || Some(k.load(Ordering::SeqCst)));
        for i in 0..50 {
            n.store(i, Ordering::SeqCst);
            assert_eq!(p.valor(), Some(i));
        }
    }
    #[test]
    fn explorador_parado_nao_segura_quem_pergunta() {
        let trava = Arc::new(AtomicBool::new(false));
        let n = Arc::new(AtomicI32::new(5));
        let (t, k) = (trava.clone(), n.clone());
        let p = Pergunta::nova(move || {
            while t.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Some(k.load(Ordering::SeqCst))
        });
        assert_eq!(p.valor(), Some(5));
        trava.store(true, Ordering::SeqCst);
        let t0 = Instant::now();
        for _ in 0..200 {
            assert_eq!(p.valor(), Some(5)); // a última resposta
        }
        // só a primeira espera; com uma espera por pergunta seriam 6 s
        assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
        n.store(3, Ordering::SeqCst);
        trava.store(false, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(p.valor(), Some(3)); // voltou a responder: vale a resposta nova
    }
    #[test]
    fn aviso_leva_copia_dos_icones() {
        unsafe {
            let app = CopyIcon(LoadIconW(None, IDI_APPLICATION).unwrap()).unwrap();
            let mut d = vec![7u8; 16];
            d[4..8].copy_from_slice(&(app.0 as usize as u32).to_le_bytes());
            // o segundo campo fica além do fim (apps antigos mandam a estrutura curta)
            let a = Aviso::novo(1, &d, [4, 14]);
            DestroyIcon(app).unwrap();
            let k = a.icones[0];
            assert!(!k.is_invalid() && k != app && a.icones[1].is_invalid());
            assert_eq!(a.dados[4..8], (k.0 as usize as u32).to_le_bytes());
            assert_eq!((&a.dados[..4], &a.dados[8..]), (&d[..4], &d[8..]));
            DestroyIcon(CopyIcon(k).unwrap()).unwrap();
            drop(a);
            assert!(CopyIcon(k).is_err());
        }
    }
    /// uma janela numa thread própria: responde ao WM_COPYDATA com o tamanho e dorme `wParam` ms no WM_APP
    fn janela() -> HWND {
        unsafe extern "system" fn proc_(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            if m == WM_COPYDATA {
                let cd = &*(l.0 as *const COPYDATASTRUCT);
                let d = std::slice::from_raw_parts(cd.lpData as *const u8, cd.cbData as usize);
                return LRESULT(cd.dwData as isize * 1000 + d.iter().map(|b| *b as isize).sum::<isize>());
            }
            if m == WM_APP {
                std::thread::sleep(Duration::from_millis(w.0 as u64));
                return LRESULT(7);
            }
            if m == WM_APP + 1 {
                // pergunta a quem perguntou antes de responder
                return SendMessageW(HWND(w.0 as *mut c_void), WM_APP, WPARAM(0), LPARAM(0));
            }
            DefWindowProcW(h, m, w, l)
        }
        let (tx, rx) = channel();
        std::thread::spawn(move || unsafe {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc_), lpszClassName: w!("WacOSTesteExplorador"), ..Default::default() });
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("WacOSTesteExplorador"), None, WS_POPUP, 0, 0, 0, 0, None, None, None, None).unwrap();
            tx.send(h.0 as isize).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        });
        HWND(rx.recv().unwrap() as *mut c_void)
    }
    #[test]
    fn repassa_traz_a_resposta_e_respeita_o_limite() {
        unsafe {
            let ex = janela();
            let d = [1u8, 2, 3];
            let cd = COPYDATASTRUCT { dwData: 4, cbData: 3, lpData: d.as_ptr() as *mut c_void };
            let s = Duration::from_secs(1);
            assert_eq!(repassa(ex, WM_COPYDATA, WPARAM(0), LPARAM(&cd as *const _ as isize), s, false), Some(4006));
            // esta thread também é uma janela: o outro lado pergunta a ela antes de responder
            let eu = CreateWindowExW(WINDOW_EX_STYLE(0), w!("WacOSTesteExplorador"), None, WS_POPUP, 0, 0, 0, 0, None, None, None, None).unwrap();
            assert_eq!(repassa(ex, WM_APP + 1, WPARAM(eu.0 as usize), LPARAM(0), s, false), Some(7));
            // o WM_NULL da sentinela a cada 50 ms não estica o limite
            let (chega, alvo) = (Arc::new(AtomicBool::new(false)), eu.0 as isize);
            let c = chega.clone();
            std::thread::spawn(move || {
                while !c.load(Ordering::SeqCst) {
                    SendMessageTimeoutW(HWND(alvo as *mut c_void), WM_NULL, WPARAM(0), LPARAM(0), SMTO_NORMAL, 1000, None);
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
            let t0 = Instant::now();
            assert_eq!(repassa(ex, WM_APP, WPARAM(1500), LPARAM(0), Duration::from_millis(200), false), None);
            let levou = t0.elapsed();
            chega.store(true, Ordering::SeqCst);
            assert!(levou >= Duration::from_millis(190) && levou < Duration::from_millis(900), "{levou:?}");
        }
    }
    #[test]
    fn mensagens_aninhadas_dividem_o_prazo() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(limite(None, t, false), ms(300));
        assert_eq!(limite(None, t, true), ms(0));
        assert_eq!(limite(Some(t + ms(300)), t + ms(100), false), ms(200));
        assert_eq!(limite(Some(t + ms(300)), t + ms(290), false), ms(10));
        assert_eq!(limite(Some(t), t + ms(900), false), ms(0));
    }
}
