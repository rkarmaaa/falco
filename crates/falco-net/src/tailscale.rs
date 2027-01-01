//! Provider Tailscale: pilota la CLI ufficiale con `--json` (§3, §9).

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use tokio::process::Command;

use crate::{NetError, NetStatus, NetworkProvider, Peer, PeerPath, TailscaleState};

const CLI_TIMEOUT: Duration = Duration::from_secs(5);

/// Servizio di rete di Falco su macOS: `tailscaled` open source con la CLI nello stesso file,
/// installato una volta come LaunchDaemon (ADR 0020). Niente app, icona o estensione di sistema.
pub const FALCO_DAEMON: &str = "/Library/Application Support/Falco/net/falco-net";
pub const FALCO_DAEMON_SOCKET: &str = "/var/run/falco-net.socket";

/// Cerca la CLI: `FALCO_TAILSCALE_BIN` (test), PATH, poi i percorsi d'installazione.
pub fn locate_cli() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FALCO_TAILSCALE_BIN") {
        return Some(PathBuf::from(p));
    }
    if let Ok(p) = which::which("tailscale") {
        return Some(p);
    }
    let candidates: &[&str] = if cfg!(windows) {
        &[r"C:\Program Files\Tailscale\tailscale.exe"]
    } else {
        &[
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/usr/local/bin/tailscale",
            "/opt/homebrew/bin/tailscale",
            // Per ultimo: un Tailscale scelto dall'utente ha la precedenza
            FALCO_DAEMON,
        ]
    };
    candidates.iter().map(PathBuf::from).find(|p| p.exists())
}

/// Comando della CLI, senza finestra di console su Windows. Quella di Falco sta dentro il servizio
/// e parla sul socket di quello, non su quello di un Tailscale installato a parte.
pub(crate) fn cli_command(bin: &std::path::Path) -> Command {
    let mut cmd = Command::new(bin);
    if bin == std::path::Path::new(FALCO_DAEMON) {
        cmd.env("TS_BE_CLI", "1").arg(format!("--socket={FALCO_DAEMON_SOCKET}"));
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

#[derive(Debug, Clone)]
pub struct Tailscale {
    bin: Option<PathBuf>,
}

impl Tailscale {
    pub fn detect() -> Self {
        Self { bin: locate_cli() }
    }

    pub fn with_bin(bin: impl Into<PathBuf>) -> Self {
        Self { bin: Some(bin.into()) }
    }

    pub(crate) fn bin(&self) -> Option<&std::path::Path> {
        self.bin.as_deref()
    }

    pub fn installed(&self) -> bool {
        self.bin.is_some()
    }

    /// Usa il servizio di rete di Falco (macOS), non un Tailscale dell'utente?
    pub fn is_falco_daemon(&self) -> bool {
        self.bin.as_deref() == Some(std::path::Path::new(FALCO_DAEMON))
    }

    /// Esegue la CLI con timeout, senza finestra di console su Windows.
    pub async fn run(&self, args: &[&str]) -> Result<Vec<u8>, NetError> {
        // `status` esce con codice ≠ 0 quando è fermo ma stampa comunque il JSON
        Ok(self.output(args, CLI_TIMEOUT).await?.stdout)
    }

    /// Come `run` per i comandi lenti (`netcheck`, `ping`).
    pub async fn run_for(&self, args: &[&str], timeout: Duration) -> Result<Vec<u8>, NetError> {
        Ok(self.output(args, timeout).await?.stdout)
    }

    /// Comando che cambia lo stato (`login`, `switch`): un codice di uscita ≠ 0 è un errore, con
    /// il motivo scritto da Tailscale. `run` lo ignora, e un login fallito risultava riuscito.
    pub async fn run_checked(&self, args: &[&str], timeout: Duration) -> Result<(), NetError> {
        let out = self.output(args, timeout).await?;
        if out.status.success() {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&out.stderr);
        let why = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("errore sconosciuto");
        Err(NetError::Failed(why.trim().chars().take(200).collect()))
    }

    async fn output(
        &self,
        args: &[&str],
        timeout: Duration,
    ) -> Result<std::process::Output, NetError> {
        let bin = self.bin.as_ref().ok_or(NetError::TailscaleMissing)?;
        let mut cmd = cli_command(bin);
        cmd.args(args).kill_on_drop(true);
        Ok(tokio::time::timeout(timeout, cmd.output()).await.map_err(|_| NetError::Timeout)??)
    }

    /// Login che finisce nel browser: restituisce l'indirizzo da aprire e lascia la CLI in attesa
    /// (al massimo 10 minuti). `None` se il login è già concluso.
    pub async fn login_url(&self, server: &str) -> Result<Option<String>, NetError> {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let bin = self.bin.as_ref().ok_or(NetError::TailscaleMissing)?;
        let mut cmd = cli_command(bin);
        cmd.args(["login", "--login-server", server])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn()?;
        let Some(err) = child.stderr.take() else { return Ok(None) };
        let mut lines = BufReader::new(err).lines();
        let mut last = String::new();
        let found = tokio::time::timeout(Duration::from_secs(30), async {
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(url) = auth_url(&line) {
                    return Some(url);
                }
                if !line.trim().is_empty() {
                    last = line.trim().chars().take(200).collect();
                }
            }
            None
        })
        .await
        .map_err(|_| NetError::Timeout)?;
        if found.is_none() {
            return if child.wait().await?.success() {
                Ok(None)
            } else {
                Err(NetError::Failed(last))
            };
        }
        tokio::spawn(async move {
            // Si continua a leggere: con il tubo chiuso la CLI terminerebbe prima del login
            let _ = tokio::time::timeout(Duration::from_secs(600), async {
                while let Ok(Some(_)) = lines.next_line().await {}
                let _ = child.wait().await;
            })
            .await;
        });
        Ok(found)
    }
}

/// Indirizzo di accesso in una riga di `tailscale login`.
fn auth_url(line: &str) -> Option<String> {
    line.split_whitespace().find(|w| w.starts_with("https://")).map(str::to_owned)
}

#[derive(Deserialize)]
struct Whois {
    #[serde(rename = "Node")]
    node: WhoisNode,
}

#[derive(Deserialize)]
struct WhoisNode {
    #[serde(rename = "StableID")]
    stable_id: String,
}

impl Tailscale {
    /// Nodo Tailscale (ID stabile) che possiede un indirizzo: doppio vincolo del §5.
    pub async fn whois(&self, ip: IpAddr) -> Result<Option<String>, NetError> {
        let out = self.run(&["whois", "--json", &ip.to_string()]).await?;
        Ok(parse_whois(&out))
    }
}

pub fn parse_whois(json: &[u8]) -> Option<String> {
    serde_json::from_slice::<Whois>(json).ok().map(|w| w.node.stable_id)
}

impl NetworkProvider for Tailscale {
    fn kind(&self) -> &'static str {
        "tailscale"
    }

    async fn status(&self) -> Result<NetStatus, NetError> {
        if !self.installed() {
            return Ok(NetStatus::missing());
        }
        let out = self.run(&["status", "--json"]).await?;
        parse_status(&out)
    }

    async fn resolve(&self, node_id: &str) -> Result<Option<IpAddr>, NetError> {
        let status = self.status().await?;
        Ok(status
            .peers
            .into_iter()
            .find(|p| p.node_id == node_id)
            .and_then(|p| p.ips.into_iter().next()))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawStatus {
    backend_state: String,
    #[serde(rename = "Self")]
    self_node: Option<RawPeer>,
    #[serde(default)]
    peer: Option<HashMap<String, RawPeer>>,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Option<Vec<IpAddr>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawPeer {
    #[serde(rename = "ID", default)]
    id: String,
    #[serde(default)]
    host_name: String,
    #[serde(rename = "OS", default)]
    os: String,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Option<Vec<IpAddr>>,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    exit_node: bool,
    #[serde(default)]
    relay: String,
    #[serde(default)]
    cur_addr: String,
}

/// Converte l'output di `tailscale status --json`.
pub fn parse_status(json: &[u8]) -> Result<NetStatus, NetError> {
    let raw: RawStatus =
        serde_json::from_slice(json).map_err(|e| NetError::BadOutput(e.to_string()))?;
    let state = match raw.backend_state.as_str() {
        "Running" => TailscaleState::Running,
        "NeedsLogin" | "NeedsMachineAuth" | "NoState" => TailscaleState::NeedsLogin,
        _ => TailscaleState::Stopped,
    };
    let exit_node_active = raw.peer.as_ref().is_some_and(|m| m.values().any(|p| p.exit_node));
    let mut peers: Vec<Peer> = raw
        .peer
        .unwrap_or_default()
        .into_values()
        .map(|p| Peer {
            path: if !p.cur_addr.is_empty() {
                PeerPath::Direct { endpoint: p.cur_addr }
            } else if !p.relay.is_empty() && p.online {
                PeerPath::Relay { region: p.relay }
            } else {
                PeerPath::Idle
            },
            node_id: p.id,
            hostname: p.host_name,
            os: p.os,
            ips: p.tailscale_ips.unwrap_or_default(),
            online: p.online,
        })
        .collect();
    peers.sort_by(|a, b| a.hostname.cmp(&b.hostname));
    Ok(NetStatus {
        state,
        self_node_id: raw.self_node.as_ref().map(|s| s.id.clone()),
        self_ips: raw.tailscale_ips.unwrap_or_default(),
        peers,
        exit_node_active,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/status_running.json");

    #[test]
    fn parses_running_status() {
        let s = parse_status(FIXTURE.as_bytes()).unwrap();
        assert_eq!(s.state, TailscaleState::Running);
        assert_eq!(s.self_ips[0].to_string(), "100.101.102.103");
        assert_eq!(s.peers.len(), 2);
        let luca = s.peers.iter().find(|p| p.hostname == "luca-pc").unwrap();
        assert!(matches!(luca.path, PeerPath::Direct { .. }));
        let mac = s.peers.iter().find(|p| p.hostname == "bea-mac").unwrap();
        assert_eq!(mac.path, PeerPath::Relay { region: "fra".into() });
        assert!(!s.exit_node_active);
    }

    #[test]
    fn whois_stable_id() {
        let j =
            br#"{"Node":{"ID":66005,"StableID":"nSTzF88PYt11CNTRL","Name":"x"},"UserProfile":{}}"#;
        assert_eq!(parse_whois(j).as_deref(), Some("nSTzF88PYt11CNTRL"));
        assert_eq!(parse_whois(b"no peer found"), None);
    }

    #[test]
    fn finds_the_login_address() {
        let url = auth_url("\thttps://headscale.example.com/register/abc");
        assert_eq!(url.as_deref(), Some("https://headscale.example.com/register/abc"));
        assert_eq!(auth_url("To authenticate, visit:"), None);
    }

    #[test]
    fn needs_login_and_garbage() {
        let s = parse_status(br#"{"BackendState":"NeedsLogin","Self":null,"Peer":null}"#).unwrap();
        assert_eq!(s.state, TailscaleState::NeedsLogin);
        assert!(parse_status(b"not json").is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn missing_cli_is_reported_as_state() {
        let ts = Tailscale { bin: None };
        assert_eq!(ts.status().await.unwrap().state, TailscaleState::Missing);
    }
}
