//! Stato del core e orchestrazione. Un solo `Core` condiviso tra IPC e tray.

use std::path::Path;
use std::process::Child;
use std::sync::Arc;

use anyhow::Context;
use falco_net::NetworkProvider;
use falco_net::tailscale::Tailscale;
use falco_proto::Status;
use falco_proto::ipc::{NetworkSummary, Notification, StateSnapshot, TailscaleState, events};
use falco_store::config::{Config, Language, Status as CfgStatus};
use falco_store::{ConfigFile, Db};
use serde_json::json;
use tokio::sync::{Mutex, broadcast, mpsc, watch};

pub const MILESTONE: &str = "M6";

/// Secondi Unix correnti.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Comandi dal menu del tray.
#[derive(Debug, Clone)]
pub enum TrayCommand {
    SetStatus(Status),
    SetAvailable(bool),
    OpenUi,
    /// Scorciatoia globale: barra rapida dell'host (§7).
    OpenHost,
    /// «Entra» dal menu del tray.
    Join(String),
    /// «Aggiorna a X.Y» dal menu del tray.
    Update,
    Quit,
}

/// Quello che il tray deve mostrare.
#[derive(Debug, Clone, PartialEq)]
pub struct TrayUpdate {
    pub language: Language,
    pub status: Status,
    pub host_available: bool,
    /// Amici in gioco con posti liberi: (ID, nome).
    pub playing: Vec<(String, String)>,
    /// Versione disponibile per l'aggiornamento.
    pub update: Option<String>,
}

impl TrayUpdate {
    pub fn from_config(c: &Config) -> Self {
        Self {
            language: c.general.language,
            status: from_cfg(c.profile.status),
            host_available: c.host.available_on_start,
            playing: Vec::new(),
            update: None,
        }
    }
}

fn from_cfg(s: CfgStatus) -> Status {
    match s {
        CfgStatus::Online => Status::Online,
        CfgStatus::Busy => Status::Busy,
        CfgStatus::Invisible => Status::Invisible,
    }
}

fn status_str(s: Status) -> &'static str {
    match s {
        Status::Online => "online",
        Status::Busy => "busy",
        Status::Invisible => "invisible",
    }
}

/// Lettura del portachiavi, che su macOS può fermarsi a chiedere la password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keychain {
    Loading,
    Ready,
    Failed(String),
}

/// Annullamento di un ingresso non ancora diventato uno stream.
#[derive(Default)]
pub struct JoinCancel {
    asked: std::sync::atomic::AtomicBool,
    wake: tokio::sync::Notify,
}

impl JoinCancel {
    pub fn cancel(&self) {
        self.asked.store(true, std::sync::atomic::Ordering::Relaxed);
        self.wake.notify_one();
    }

    pub fn cancelled(&self) -> bool {
        self.asked.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub async fn wait(&self) {
        self.wake.notified().await;
    }
}

pub type Shared = Arc<Mutex<Core>>;
type Notify = Box<dyn Fn(TrayUpdate) + Send + Sync>;

pub struct Core {
    pub config: ConfigFile,
    pub db: Db,
    pub net: Tailscale,
    pub host_available: bool,
    pub host: crate::host::Host,
    pub streaming: bool,
    /// Sessione da ospite in corso e comando per chiuderla.
    pub session: Option<serde_json::Value>,
    pub session_stop: Option<tokio::sync::oneshot::Sender<()>>,
    pub last_self_ips: Vec<std::net::IpAddr>,
    /// Identità locale; `None` finché l'utente non completa l'onboarding.
    pub me: Option<crate::identity::Me>,
    /// Presenza degli amici, aggiornata dal ciclo di `social::run`.
    pub live: std::collections::HashMap<String, crate::social::Live>,
    /// Finestre collegate all'IPC: decide la frequenza di aggiornamento.
    pub ui_clients: usize,
    /// C'è almeno una finestra: chi serve solo alla finestra dorme finché è falso.
    ui_open: watch::Sender<bool>,
    pub keychain: watch::Sender<Keychain>,
    /// Si sta condividendo: il controllo del motore dorme finché è falso.
    hosting: watch::Sender<bool>,
    /// Sveglia il ciclo di presenza (aggiornamento immediato).
    pub poke: Arc<tokio::sync::Notify>,
    /// Richieste in attesa di approvazione dell'host.
    pub approvals: std::collections::HashMap<String, crate::invites::Approval>,
    /// Ospiti collegati alla sessione che ospito.
    pub guests: std::collections::HashMap<String, crate::access::ActiveGuest>,
    /// Espulsi: anche chi entra da solo deve farsi riaccettare.
    pub kicked: std::collections::HashSet<String>,
    /// Richieste «bussa» in attesa di risposta.
    pub knocks: std::collections::HashMap<String, crate::access::Knock>,
    /// Inviti a giocare arrivati a finestra chiusa (ID → nome e ora), consegnati quando si apre.
    pub play_invites: std::collections::HashMap<String, (String, i64)>,
    /// Ingresso da un amico in corso (bussa, collegamento): si può annullare.
    pub joining: Option<Arc<JoinCancel>>,
    /// Sessione da ospite in corso: ID dell'amico che ospita.
    pub joined: Option<String>,
    /// «Esco» ancora in viaggio verso l'host appena lasciato.
    pub leaving: Option<tokio::task::JoinHandle<()>>,
    /// «Disponibile» scelto dall'utente (non un avvio temporaneo per il pairing).
    pub user_available: bool,
    /// Input da riapplicare in Sunshine appena non ci sono ospiti.
    pub inputs_pending: bool,
    /// Attivo solo con ospiti collegati.
    pub input_monitor: Option<crate::input_monitor::InputMonitor>,
    /// Altri Falco visti nella rete locale (provider LAN), per ID.
    pub lan_peers: std::collections::HashMap<String, falco_net::lan::LanPeer>,
    /// Aggiornamento disponibile (ADR 0008).
    pub update: Option<crate::updater::Available>,
    /// Cartella dei dati locali (motori, aggiornamenti).
    pub data_dir: std::path::PathBuf,
    /// Errori recenti per il report di debug.
    pub errors: crate::debug::ErrorLog,
    ui: Option<Child>,
    events: broadcast::Sender<Notification>,
    notify_tray: Notify,
}

/// Una volta sola: il vecchio default «tailscale» senza OAuth passa alla rete Falco (ADR 0017),
/// che non chiede chiavi né account. Chi ha configurato l'OAuth resta sulla propria tailnet.
fn migrate_provider(config: &mut ConfigFile, db: &Db) {
    const KEY: &str = "migrated-falco-provider";
    if db.meta(KEY).ok().flatten().is_some() {
        return;
    }
    let old = config.config().network.provider == falco_store::config::Provider::Tailscale;
    if old && !crate::invites::oauth_configured() {
        match config.set("network.provider", &serde_json::json!("falco")) {
            Ok(_) => tracing::info!("provider di rete: tailscale → falco"),
            Err(e) => tracing::warn!("provider non migrato: {e}"),
        }
    }
    let _ = db.set_meta(KEY, "1");
}

impl Core {
    pub fn new(
        config: ConfigFile,
        db_path: &Path,
        data_dir: &Path,
        notify_tray: Notify,
    ) -> anyhow::Result<Self> {
        let db = Db::open(db_path)?;
        // Già noto per questo eseguibile di Sunshine: si parte subito con il filtro per ospite
        let per_client = crate::host::Host::engine_fingerprint().is_some_and(|fp| {
            db.meta("sunshine-per-client").ok().flatten() == Some(format!("{fp}:true"))
        });
        Ok(Self {
            config,
            db,
            net: Tailscale::detect(),
            host_available: false,
            host: {
                let mut h = crate::host::Host::new(data_dir);
                h.per_client = per_client;
                h
            },
            streaming: false,
            session: None,
            session_stop: None,
            last_self_ips: Vec::new(),
            me: None,
            live: std::collections::HashMap::new(),
            ui_clients: 0,
            ui_open: watch::channel(false).0,
            keychain: watch::channel(Keychain::Loading).0,
            hosting: watch::channel(false).0,
            poke: Arc::new(tokio::sync::Notify::new()),
            approvals: std::collections::HashMap::new(),
            guests: std::collections::HashMap::new(),
            kicked: std::collections::HashSet::new(),
            knocks: std::collections::HashMap::new(),
            play_invites: std::collections::HashMap::new(),
            joining: None,
            joined: None,
            leaving: None,
            user_available: false,
            inputs_pending: false,
            input_monitor: None,
            lan_peers: std::collections::HashMap::new(),
            update: None,
            data_dir: data_dir.to_path_buf(),
            errors: crate::debug::ErrorLog::default(),
            ui: None,
            events: broadcast::channel(64).0,
            notify_tray,
        })
    }

    /// Notifica di sistema (richieste di ingresso, inviti accettati).
    pub fn notify_user(&self, title: &str, body: &str) {
        let r = notify_rust::Notification::new().appname("Falco").summary(title).body(body).show();
        if let Err(e) = r {
            tracing::warn!("notifica non mostrata: {e}");
        }
    }

    /// Errore di un'attività di sfondo: registrato e inviato alla UI.
    pub fn record_error(&mut self, source: &str, message: &str, data: Option<serde_json::Value>) {
        tracing::warn!("{source}: {message}");
        self.errors.push(source, None, message, data.clone());
        self.emit(
            events::ERROR_OCCURRED,
            json!({ "source": source, "message": message, "data": data }),
        );
    }

    /// Una finestra si è collegata o scollegata.
    pub fn ui_changed(&mut self, connected: bool) {
        self.ui_clients =
            if connected { self.ui_clients + 1 } else { self.ui_clients.saturating_sub(1) };
        self.ui_open.send_replace(self.ui_clients > 0);
        // Le icone degli input si vedono solo nella finestra
        crate::access::sync_input_monitor(self);
    }

    pub fn live_remove(&mut self, id: &str) {
        self.live.remove(id);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Notification> {
        self.events.subscribe()
    }

    pub fn event_sender(&self) -> broadcast::Sender<Notification> {
        self.events.clone()
    }

    pub fn emit(&self, method: &str, params: serde_json::Value) {
        // Nessun client connesso non è un errore
        let _ = self.events.send(Notification::new(method, params));
    }

    pub fn status(&self) -> Status {
        from_cfg(self.config.config().profile.status)
    }

    pub fn refresh_tray(&self) {
        (self.notify_tray)(TrayUpdate {
            language: self.config.config().general.language,
            status: self.status(),
            host_available: self.host_available,
            playing: crate::social::playing(self),
            update: self.update.as_ref().map(|u| u.version.clone()),
        });
    }

    /// Stato della rete; il chiamante non tiene `&Core` durante l'attesa.
    pub async fn net_status(net: Tailscale) -> falco_net::NetStatus {
        net.status().await.unwrap_or_else(|e| {
            tracing::warn!("stato Tailscale non disponibile: {e}");
            falco_net::NetStatus {
                state: TailscaleState::Stopped,
                ..falco_net::NetStatus::missing()
            }
        })
    }

    pub fn snapshot(&mut self, net: &falco_net::NetStatus) -> StateSnapshot {
        self.last_self_ips.clone_from(&net.self_ips);
        StateSnapshot {
            host: serde_json::to_value(&self.host.state).unwrap_or_default(),
            version: env!("CARGO_PKG_VERSION").into(),
            milestone: MILESTONE.into(),
            status: self.status(),
            host_available: self.host_available,
            streaming: self.streaming,
            network: NetworkSummary {
                provider: "tailscale".into(),
                tailscale: net.state,
                self_ips: net.self_ips.iter().map(ToString::to_string).collect(),
                exit_node_active: net.exit_node_active,
            },
            friends_count: self.db.friend_count().unwrap_or(0),
            has_profile: self.me.is_some(),
            oauth_configured: crate::invites::oauth_configured(),
            session: self.session.clone(),
            update: self.update.as_ref().map(|u| u.version.clone()),
        }
    }

    pub fn set_status(&mut self, s: Status) -> Result<(), falco_store::ConfigError> {
        self.config.set("profile.status", &json!(status_str(s)))?;
        self.emit(events::PRESENCE_CHANGED, json!({ "self": { "status": s } }));
        self.refresh_tray();
        Ok(())
    }

    fn publish_host(&self) {
        self.hosting.send_replace(self.host_available);
        self.emit(events::HOST_STATE, serde_json::to_value(&self.host.state).unwrap_or_default());
        self.emit(
            events::PRESENCE_CHANGED,
            json!({ "self": { "hostAvailable": self.host_available } }),
        );
        self.refresh_tray();
    }

    /// Percorso di rete verso un host, per scegliere il bitrate (§8.2).
    pub fn path_to(
        &self,
        address: &str,
        net: &falco_net::NetStatus,
    ) -> falco_engines::moonlight::NetPath {
        use falco_engines::moonlight::NetPath;
        let host = address.rsplit_once(':').map_or(address, |(h, _)| h);
        let Ok(ip) = host.parse::<std::net::IpAddr>() else { return NetPath::Lan };
        let cap = self.config.config().network.relay_bitrate_cap_kbps;
        let relayed = net
            .peers
            .iter()
            .any(|p| p.ips.contains(&ip) && matches!(p.path, falco_net::PeerPath::Relay { .. }));
        match ip {
            _ if relayed => NetPath::Relay { cap_kbps: cap },
            std::net::IpAddr::V4(v4) if v4.is_loopback() || v4.is_private() => NetPath::Lan,
            _ if net.self_ips.contains(&ip) => NetPath::Lan,
            // Banda in upload dell'host ignota fino al test di banda (M5)
            _ => NetPath::Internet { host_upload_kbps: 50_000 },
        }
    }

    /// Chiude la UI (uscita dal tray, riavvio per aggiornamento). Su macOS è quasi sempre lei ad
    /// aver avviato il core: non è un nostro processo figlio e va avvisata.
    async fn close_ui(&mut self) {
        self.emit(events::APP_QUIT, serde_json::Value::Null);
        if self.ui_clients > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        if let Some(mut ui) = self.ui.take() {
            let _ = ui.kill();
        }
    }

    /// Apre la UI se non è già aperta. La UI è un processo separato (§10).
    pub fn open_ui(&mut self) {
        self.open_ui_at(None);
    }

    /// Apre la UI su una sezione; se è già aperta, la porta su quella sezione.
    pub fn open_ui_at(&mut self, section: Option<&str>) {
        let args: Vec<String> =
            section.map(|s| vec!["--section".into(), s.into()]).unwrap_or_default();
        if self.ui_running() {
            if let Some(s) = section {
                self.emit(events::UI_NAVIGATE, json!({ "section": s }));
            }
            return;
        }
        self.spawn_ui(&args);
    }

    /// Link `falco://invite/…` aperto dal sistema: la UI mostra «Accetta invito».
    pub fn open_link(&mut self, link: &str) {
        if self.ui_running() {
            self.emit(events::UI_OPEN_LINK, json!({ "link": link }));
        } else {
            self.spawn_ui(&["--link".into(), link.into()]);
        }
    }

    fn ui_running(&mut self) -> bool {
        self.ui.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    fn spawn_ui(&mut self, args: &[String]) {
        let exe = std::env::current_exe().ok().and_then(|p| {
            p.parent().map(|d| d.join(if cfg!(windows) { "falco-ui.exe" } else { "falco-ui" }))
        });
        match exe.map(|p| std::process::Command::new(&p).args(args).spawn()) {
            Some(Ok(child)) => self.ui = Some(child),
            Some(Err(e)) => tracing::warn!("UI non avviata: {e}"),
            None => tracing::warn!("percorso della UI non trovato"),
        }
    }

    pub async fn shutdown(&mut self) {
        self.close_ui().await;
        self.host.stop().await;
    }
}

/// «Disponibile»: avvia o ferma Sunshine e segue l'avvio fino a «pronto». Gira in un'attività sua:
/// se chi la chiede smette di aspettare (timeout, connessione chiusa), l'avvio arriva comunque in
/// fondo invece di restare per sempre «in avvio».
pub async fn set_available(shared: Shared, available: bool) {
    let task = tokio::spawn(async move {
        if apply_available(&shared, available).await {
            apply_available(&shared, false).await;
            apply_available(&shared, true).await;
        }
    });
    if let Err(e) = task.await {
        tracing::error!("condivisione: {e}");
    }
}

/// Un solo passaggio di [`set_available`]; vero se il motore va riavviato subito.
async fn apply_available(shared: &Shared, available: bool) -> bool {
    use crate::host::HostState;
    let mut c = shared.lock().await;
    c.host_available = available;
    if !available {
        c.host.stop().await;
        c.guests.clear();
        crate::access::emit_guests(&mut c);
        c.publish_host();
        return false;
    }
    let alive = c.host.alive();
    match c.host.state {
        // Già attivo (due clic, tray e finestra insieme): chi è collegato resta collegato
        HostState::Ready if alive => {
            c.publish_host();
            return false;
        }
        HostState::Starting => {
            drop(c);
            wait_started(shared).await;
            return false;
        }
        _ => {}
    }
    let epoch = c.host.begin();
    c.publish_host();
    if !c.host.gpu_known() {
        // PowerShell: circa un secondo, mai con il core bloccato
        drop(c);
        let gpu = tokio::task::spawn_blocking(falco_engines::sunshine::detect_gpu).await.ok();
        c = shared.lock().await;
        c.host.set_gpu(gpu);
        if c.host.epoch != epoch {
            return false;
        }
    }
    let cfg = c.config.config().clone();
    let inputs = crate::access::wanted_inputs(&c);
    if let Err(e) = c.host.start(&cfg, inputs).await {
        // `stop` prima: un processo a metà avvio bloccherebbe il prossimo «Condividi»
        c.host.stop().await;
        c.record_error("host.start", &format!("{e:#}"), None);
        c.host.state = HostState::Error(format!("{e:#}"));
        c.host_available = false;
        c.publish_host();
        return false;
    }
    let Some(api) = c.host.api_any() else { return false };
    drop(c);
    // Fino a 90 s, ma se il processo muore si smette subito di aspettare
    let mut ready = false;
    for _ in 0..90 {
        if crate::host::Host::api_ready(api.clone()).await {
            ready = true;
            break;
        }
        {
            let mut c = shared.lock().await;
            if c.host.epoch != epoch || !c.host.alive() {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    if ready {
        // Amici rimossi mentre non si condivideva: via prima di accettare qualcuno
        crate::access::revoke_pending(shared).await;
    }
    let mut c = shared.lock().await;
    // Fermata (o fermata e ripartita) nel frattempo: di questa se ne occupa l'altra chiamata
    if c.host.epoch != epoch {
        return false;
    }
    c.guests.clear();
    crate::access::emit_guests(&mut c);
    if !(ready && c.host.alive()) {
        // Processo fermato: il prossimo «Condividi» riparte da capo invece di restare appeso
        let why = c.host.failure_reason();
        c.host.stop().await;
        c.host_available = false;
        let msg = match why {
            Some(w) => format!("il motore host non è partito: {w}"),
            None => "il motore host non risponde".into(),
        };
        c.record_error("host.start", &msg, None);
        c.host.state = HostState::Error(msg);
        c.publish_host();
        return false;
    }
    c.host.state = HostState::Ready;
    c.publish_host();
    drop(c);
    // Permessi per ospite dentro Sunshine? Si scopre una volta per eseguibile; se cambia,
    // un riavvio subito (prima che entri qualcuno) accende o spegne i dispositivi nel motore
    let supported =
        tokio::task::spawn_blocking(move || api.supports_client_inputs()).await.unwrap_or(false);
    let mut c = shared.lock().await;
    if c.host.epoch != epoch {
        return false;
    }
    if supported != c.host.per_client {
        c.host.per_client = supported;
        if let Some(fp) = crate::host::Host::engine_fingerprint() {
            let _ = c.db.set_meta("sunshine-per-client", &format!("{fp}:{supported}"));
        }
        if c.guests.is_empty() {
            tracing::info!("filtro input per ospite: {supported}, riavvio del motore");
            return true;
        }
    }
    drop(c);
    // Client degli amici allineati ai permessi appena l'host è pronto
    crate::access::apply_all(shared).await;
    false
}

/// Un avvio è già in corso: se ne aspetta l'esito invece di farne partire un altro.
async fn wait_started(shared: &Shared) {
    for _ in 0..240 {
        if shared.lock().await.host.state != crate::host::HostState::Starting {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// Riavvii automatici del motore host concessi in `WATCHDOG_WINDOW`, poi ci si arrende.
const WATCHDOG_RESTARTS: usize = 3;
const WATCHDOG_WINDOW: std::time::Duration = std::time::Duration::from_secs(600);

/// Sorveglia Sunshine mentre si condivide. Prima lo si controllava solo all'avvio: se poi si
/// chiudeva o si bloccava, la presenza diceva ancora «si può entrare» e gli ospiti restavano
/// appesi. Processo chiuso o API muta per due controlli di fila: riavvio, al massimo
/// `WATCHDOG_RESTARTS` volte in `WATCHDOG_WINDOW`, poi errore e condivisione spenta.
async fn host_watchdog(shared: Shared) {
    let mut restarts: Vec<std::time::Instant> = Vec::new();
    let mut silent = 0u8;
    let mut tick = 0u32;
    let mut hosting = shared.lock().await.hosting.subscribe();
    loop {
        // Fuori dalla condivisione nessun risveglio (§10)
        if hosting.wait_for(|on| *on).await.is_err() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        tick = tick.wrapping_add(1);
        let (ready, alive, api) = {
            let mut c = shared.lock().await;
            let ready = c.host_available && c.host.state == crate::host::HostState::Ready;
            (ready, c.host.alive(), c.host.api())
        };
        if !ready {
            silent = 0;
            continue;
        }
        // Processo vivo: ogni 30 s si verifica anche che l'API risponda (motore bloccato)
        let answering = if !alive {
            false
        } else if tick.is_multiple_of(6) {
            match api {
                Some(api) => crate::host::Host::api_ready(api).await,
                None => false,
            }
        } else {
            true
        };
        silent = if answering { 0 } else { silent + 1 };
        if alive && silent < 2 {
            continue;
        }
        silent = 0;
        let why = {
            let mut c = shared.lock().await;
            // «Interrompi» premuto durante il controllo: non va riacceso
            if !c.host_available || c.host.state != crate::host::HostState::Ready {
                continue;
            }
            c.host.failure_reason().unwrap_or_else(|| "non risponde".into())
        };
        restarts.retain(|t| t.elapsed() < WATCHDOG_WINDOW);
        if restarts.len() >= WATCHDOG_RESTARTS {
            let msg = format!("il motore host si è fermato più volte: {why}");
            tracing::warn!("{msg}");
            let mut c = shared.lock().await;
            c.host.stop().await;
            c.host_available = false;
            c.guests.clear();
            crate::access::emit_guests(&mut c);
            c.record_error("host.watchdog", &msg, None);
            c.host.state = crate::host::HostState::Error(msg);
            c.publish_host();
            continue;
        }
        restarts.push(std::time::Instant::now());
        tracing::warn!("motore host fermo ({why}): riavvio");
        {
            let mut c = shared.lock().await;
            if !c.host_available {
                continue;
            }
            c.host.stop().await;
        }
        set_available(shared.clone(), true).await;
    }
}

/// Motore host pronto prima di accettare qualcuno (handshake): lo avvia se serve.
/// Entro 75 s, meno dell'attesa dell'ospite, così l'errore arriva a lui invece di un timeout.
pub async fn ensure_host_ready(shared: &Shared) -> Result<(), String> {
    use crate::host::HostState;
    if matches!(shared.lock().await.host.state, HostState::Ready) {
        return Ok(());
    }
    let started = tokio::time::timeout(
        std::time::Duration::from_secs(75),
        set_available(shared.clone(), true),
    )
    .await;
    match (&shared.lock().await.host.state, started) {
        (HostState::Ready, _) => Ok(()),
        (HostState::Error(m), _) => Err(m.clone()),
        _ => Err("il motore host è troppo lento ad avviarsi".into()),
    }
}

/// Eventi di Tailscale mentre la finestra è aperta: presenza subito e stato della rete in alto
/// sempre vero. Nel tray basta il giro ogni minuto, e si risparmia un processo della CLI acceso
/// tutto il giorno.
async fn follow_network(shared: Shared) {
    let (poke, events, mut open) = {
        let c = shared.lock().await;
        (c.poke.clone(), c.event_sender(), c.ui_open.subscribe())
    };
    loop {
        if open.wait_for(|on| *on).await.is_err() {
            return;
        }
        // Riletto ogni volta: Tailscale può essere stato installato nel frattempo
        let ts = shared.lock().await.net.clone();
        let watch = falco_net::diagnostics::watch_ipn(&ts, |state_changed| {
            poke.notify_one();
            if state_changed {
                let _ = events.send(Notification::new(
                    events::PRESENCE_CHANGED,
                    json!({ "self": { "tailscale": true } }),
                ));
            }
        });
        tokio::select! {
            () = watch => tokio::time::sleep(std::time::Duration::from_secs(30)).await,
            () = async { let _ = open.wait_for(|on| !*on).await; } => {}
        }
    }
}

/// Legge identità e credenziali in background. Prima succedeva all'avvio, prima ancora di aprire
/// l'IPC: su un Mac appena aggiornato la richiesta di password lasciava la finestra senza core.
pub fn open_keychain(c: &Core, shared: Shared) {
    c.keychain.send_replace(Keychain::Loading);
    tokio::spawn(async move {
        let read = tokio::task::spawn_blocking(|| {
            crate::invites::read_oauth();
            crate::identity::load_key()
        })
        .await;
        let mut c = shared.lock().await;
        let me = match read {
            Ok(Ok(Some(key))) => crate::identity::Me::load(&c.db, key),
            Ok(Ok(None)) => Ok(None),
            Ok(Err(e)) => Err(e),
            Err(e) => Err(e.into()),
        };
        match me {
            Ok(me) => {
                // Un profilo creato nel frattempo resta
                if c.me.is_none() {
                    c.me = me;
                }
                let core = &mut *c;
                migrate_provider(&mut core.config, &core.db);
                c.keychain.send_replace(Keychain::Ready);
                let has_profile = c.me.is_some();
                c.emit(events::PRESENCE_CHANGED, json!({ "self": { "hasProfile": has_profile } }));
                c.poke.notify_one();
                crate::hub::poke();
            }
            Err(e) => {
                let why = format!("{e:#}");
                c.record_error("identity.load", &why, None);
                c.keychain.send_replace(Keychain::Failed(why));
            }
        }
    });
}

/// Corpo del runtime: server IPC e comandi dal tray. Errore se l'IPC non si apre: senza, la
/// finestra non può collegarsi e un core acceso ma muto sarebbe peggio di uno chiuso.
pub async fn run(
    core: Core,
    mut tray_rx: mpsc::UnboundedReceiver<TrayCommand>,
) -> anyhow::Result<()> {
    let listener = falco_proto::transport::listen().context("IPC non disponibile")?;
    let shared: Shared = Arc::new(Mutex::new(core));
    shared.lock().await.refresh_tray();

    let server = tokio::spawn(crate::ipc::serve(shared.clone(), listener));
    open_keychain(&*shared.lock().await, shared.clone());
    let presence_server = tokio::spawn(crate::fpp_server::run(shared.clone()));
    let presence_client = tokio::spawn(crate::social::run(shared.clone()));
    let access = tokio::spawn(crate::access::run(shared.clone()));
    // Eventi di Tailscale (LocalAPI): aggiornano subito la presenza invece di aspettare il timer
    let lan = tokio::spawn(crate::netmodes::lan_task(shared.clone()));
    let updates = tokio::spawn(crate::updater::run(shared.clone()));
    let hub = tokio::spawn(crate::hub::run(shared.clone()));
    let watchdog = tokio::spawn(host_watchdog(shared.clone()));
    let ipn = tokio::spawn(follow_network(shared.clone()));
    let available = shared.lock().await.config.config().host.available_on_start;
    if available {
        tokio::spawn(set_available(shared.clone(), true));
    }

    while let Some(cmd) = tray_rx.recv().await {
        if let TrayCommand::Join(id) = &cmd {
            let (s, id) = (shared.clone(), id.clone());
            tokio::spawn(async move {
                if let Err(e) = crate::ipc::join_friend(&s, &id, "Desktop").await {
                    s.lock().await.notify_user("Non sono riuscito a entrare", &e.message);
                }
            });
            continue;
        }
        if matches!(cmd, TrayCommand::Update) {
            let s = shared.clone();
            tokio::spawn(async move {
                if let Err(e) = crate::updater::install(&s).await {
                    s.lock().await.notify_user("Aggiornamento non riuscito", &format!("{e:#}"));
                }
            });
            continue;
        }
        if let TrayCommand::SetAvailable(a) = cmd {
            shared.lock().await.user_available = a;
            tokio::spawn(set_available(shared.clone(), a));
            continue;
        }
        let mut core = shared.lock().await;
        match cmd {
            TrayCommand::SetStatus(s) => {
                if let Err(e) = core.set_status(s) {
                    tracing::error!("stato non salvato: {e}");
                }
            }
            TrayCommand::OpenUi => core.open_ui(),
            TrayCommand::OpenHost => core.open_ui_at(Some("host")),
            TrayCommand::Quit => {
                core.shutdown().await;
                break;
            }
            TrayCommand::SetAvailable(_) | TrayCommand::Join(_) | TrayCommand::Update => {}
        }
    }
    server.abort();
    presence_server.abort();
    presence_client.abort();
    access.abort();
    ipn.abort();
    lan.abort();
    updates.abort();
    hub.abort();
    watchdog.abort();
    Ok(())
}
