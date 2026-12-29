//! Integrazione con il sistema (§14): avvio con il sistema, schema `falco://`, Tailscale.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;

/// Nome di questo PC in minuscolo. `COMPUTERNAME` esiste solo su Windows: sul Mac ogni
/// dispositivo si chiamava «falco».
pub fn device_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(sysinfo::System::host_name)
        .map(|n| n.trim_end_matches(".local").to_lowercase())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "falco".into())
}

fn exe_path() -> anyhow::Result<String> {
    Ok(std::env::current_exe()?.to_string_lossy().into_owned())
}

/// Allinea l'avvio con il sistema a `general.start_with_system`.
///
/// Su Windows solo per l'utente corrente (HKCU): un core avviato da amministratore scriverebbe
/// in HKLM una voce che poi, da utente normale, non si può più togliere. Da attivo la voce si
/// riscrive sempre, così un percorso vecchio (reinstallazione, build di sviluppo) si corregge.
pub fn sync_autostart(enabled: bool) -> anyhow::Result<()> {
    let al = auto_launch::AutoLaunchBuilder::new()
        .set_app_name("Falco")
        .set_app_path(&exe_path()?)
        .set_args(&["--autostart"])
        .set_windows_enable_mode(auto_launch::WindowsEnableMode::CurrentUser)
        .build()?;
    if enabled {
        al.enable().context("avvio con il sistema non attivato")?;
    } else if al.is_enabled().unwrap_or(true) {
        al.disable()?;
    }
    Ok(())
}

/// Registra `falco://` per l'utente corrente (Windows). Su macOS lo fa `Info.plist`.
#[cfg(windows)]
pub fn register_url_scheme() -> anyhow::Result<()> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let exe = exe_path()?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (root, _) = hkcu.create_subkey(r"Software\Classes\falco")?;
    root.set_value("", &"URL:Falco")?;
    root.set_value("URL Protocol", &"")?;
    let (icon, _) = root.create_subkey("DefaultIcon")?;
    icon.set_value("", &format!("\"{exe}\",0"))?;
    let (cmd, _) = root.create_subkey(r"shell\open\command")?;
    cmd.set_value("", &format!("\"{exe}\" --open-link \"%1\""))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn register_url_scheme() -> anyhow::Result<()> {
    Ok(())
}

/// La rete è già stata chiesta in questa esecuzione: chi annulla non rivede la conferma di
/// continuo, si riprova da Impostazioni o al prossimo avvio.
static NETWORK_ASKED: AtomicBool = AtomicBool::new(false);

pub fn network_asked() -> bool {
    NETWORK_ASKED.load(Ordering::Relaxed)
}

/// Prepara la rete senza procedure manuali e senza app in vista: una sola conferma di sistema.
/// Su macOS installa il servizio incluso in Falco (ADR 0020), su Windows il client ufficiale.
pub async fn install_tailscale(download_dir: &Path) -> anyhow::Result<()> {
    NETWORK_ASKED.store(true, Ordering::Relaxed);
    if cfg!(windows) {
        install_windows_client(download_dir).await
    } else {
        install_network_daemon().await
    }
}

const TAILSCALE_URL: &str = "https://pkgs.tailscale.com/stable/tailscale-setup-latest-amd64.msi";

/// Dopo l'MSI: niente icona di Tailscale all'accesso. Il servizio resta attivo da solo
/// (`UnattendedMode`) e si aggiorna da solo; se serve, l'app si apre dal menu Start.
fn windows_install_script(msi: &str) -> String {
    let msi = msi.replace('\'', "''");
    format!(
        "$ErrorActionPreference = 'Stop'; $p = Start-Process msiexec -Wait -PassThru -ArgumentList '/i \"{msi}\" /quiet /norestart \
         TS_NOLAUNCH=1 TS_UNATTENDEDMODE=always TS_INSTALLUPDATES=always'; \
         Remove-Item -Force -ErrorAction SilentlyContinue \
         (Join-Path ([Environment]::GetFolderPath('CommonStartup')) 'Tailscale.lnk'); \
         if ($p.ExitCode -eq 3010) {{ exit 0 }}; exit $p.ExitCode"
    )
}

/// Avvia un programma, lo aspetta e ne restituisce il codice di uscita. Senza `Stop`, se non parte
/// (UAC annullata) `$p` resta vuoto ed `exit $null` vale 0: la rete risultava installata.
fn run_and_wait_script(program: &str, args: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'; \
         $p = Start-Process {program} -Wait -PassThru -WindowStyle Hidden -ArgumentList '{args}'; \
         exit $p.ExitCode"
    )
}

/// Script per `powershell -EncodedCommand` (UTF-16LE in base64): nessun problema di virgolette.
fn encoded_powershell(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    data_encoding::BASE64.encode(&utf16)
}

async fn install_windows_client(download_dir: &Path) -> anyhow::Result<()> {
    let file = download_dir.join("tailscale-setup.msi");
    let f2 = file.clone();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let mut resp =
            ureq::get(TAILSCALE_URL).call().context("download di Tailscale non riuscito")?;
        let mut out = std::fs::File::create(&f2)?;
        std::io::copy(&mut resp.body_mut().as_reader(), &mut out)?;
        Ok(())
    })
    .await??;
    verify_signature(&file).await?;
    // Una richiesta UAC, nessuna se lo chiama l'installer di Falco (già amministratore)
    let inner = encoded_powershell(&windows_install_script(&file.to_string_lossy()));
    let script = run_and_wait_script(
        "powershell -Verb RunAs",
        &format!("-NoProfile -NonInteractive -EncodedCommand {inner}"),
    );
    let status = no_window(tokio::process::Command::new("powershell").args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &script,
    ]))
    .status()
    .await?;
    let _ = std::fs::remove_file(&file);
    anyhow::ensure!(status.success(), "installazione di Tailscale annullata o non riuscita");
    Ok(())
}

/// Servizio di rete dentro il pacchetto: `Falco.app/Contents/Helpers/falco-net`.
fn bundled_daemon() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?.parent()?.join("../Helpers/falco-net");
    p.canonicalize().ok().filter(|p| p.is_file())
}

/// Versione di `falco-net`: la prima riga di `tailscale version`.
async fn daemon_version(bin: &Path) -> Option<String> {
    let mut cmd = tokio::process::Command::new(bin);
    let out = cmd.env("TS_BE_CLI", "1").arg("version").kill_on_drop(true).output();
    let out = tokio::time::timeout(std::time::Duration::from_secs(5), out).await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.lines().next().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty())
}

/// Il servizio installato è di una versione diversa da quella nel pacchetto?
pub async fn daemon_outdated() -> bool {
    let Some(bundled) = bundled_daemon() else { return false };
    let new = daemon_version(&bundled).await;
    let old = daemon_version(Path::new(falco_net::tailscale::FALCO_DAEMON)).await;
    new.is_some() && new != old
}

const DAEMON_LABEL: &str = "app.falco.net";

/// Testo tra apici singoli per `sh`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn daemon_plist() -> String {
    use falco_net::tailscale::{FALCO_DAEMON, FALCO_DAEMON_SOCKET};
    let state = Path::new(FALCO_DAEMON).with_file_name("state");
    let args = [
        FALCO_DAEMON.to_owned(),
        format!("--socket={FALCO_DAEMON_SOCKET}"),
        format!("--statedir={}", state.display()),
        "--port=41641".into(),
        // I log del servizio non partono verso Tailscale
        "--no-logs-no-support".into(),
    ]
    .map(|a| format!("<string>{a}</string>"))
    .concat();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict><key>Label</key><string>{DAEMON_LABEL}</string>\
         <key>ProgramArguments</key><array>{args}</array>\
         <key>RunAtLoad</key><true/><key>KeepAlive</key><true/></dict></plist>\n"
    )
}

/// Script eseguito una volta come amministratore: copia il servizio in una cartella che solo
/// root può modificare, lo registra in launchd e lascia che `user` lo piloti senza password.
fn daemon_install_script(source: &str, user: &str) -> String {
    use falco_net::tailscale::{FALCO_DAEMON, FALCO_DAEMON_SOCKET};
    let bin = Path::new(FALCO_DAEMON);
    let dir = bin.parent().map(|d| d.display().to_string()).unwrap_or_default();
    let plist = format!("/Library/LaunchDaemons/{DAEMON_LABEL}.plist");
    format!(
        "set -e\n\
         launchctl bootout system/{DAEMON_LABEL} 2>/dev/null || true\n\
         install -d -o root -g wheel -m 755 {parent} {dir}\n\
         install -o root -g wheel -m 755 {source} {bin}\n\
         xattr -c {bin}\n\
         printf %s {xml} > {plist}\n\
         chown root:wheel {plist}\n\
         chmod 644 {plist}\n\
         n=0; until launchctl bootstrap system {plist}; do n=$((n+1)); [ $n -lt 10 ] || exit 1; sleep 1; done\n\
         export TS_BE_CLI=1\n\
         n=0; until {bin} --socket={FALCO_DAEMON_SOCKET} set --operator={user}; do n=$((n+1)); [ $n -lt 20 ] || exit 1; sleep 0.5; done\n",
        parent = sh_quote(
            Path::new(&dir).parent().map(|d| d.to_string_lossy()).as_deref().unwrap_or("/")
        ),
        dir = sh_quote(&dir),
        source = sh_quote(source),
        bin = sh_quote(FALCO_DAEMON),
        xml = sh_quote(&daemon_plist()),
        user = sh_quote(user),
    )
}

async fn install_network_daemon() -> anyhow::Result<()> {
    let source =
        bundled_daemon().context("il servizio di rete non è in questo pacchetto di Falco")?;
    let user = std::env::var("USER").context("utente di macOS non trovato")?;
    let script = daemon_install_script(&source.to_string_lossy(), &user);
    // Script e testo passano come argomenti: niente da proteggere dentro AppleScript
    let out = tokio::process::Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "do shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges",
            "-e",
            "end run",
            &script,
            "Falco prepara la rete sicura per giocare con gli amici. Si fa una volta sola.",
        ])
        .output()
        .await?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        // -128: l'utente ha premuto «Annulla»
        anyhow::ensure!(!why.contains("-128"), "rete non installata: richiesta annullata");
        anyhow::bail!("rete non installata: {why}");
    }
    Ok(())
}

/// Nessuna finestra di console per i comandi di servizio (su Windows lampeggerebbe).
fn no_window(cmd: &mut tokio::process::Command) -> &mut tokio::process::Command {
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

/// L'MSI deve essere firmato da Tailscale (Authenticode).
async fn verify_signature(file: &Path) -> anyhow::Result<()> {
    let path = file.to_string_lossy().replace('\'', "''");
    let script = format!(
        "$s = Get-AuthenticodeSignature '{path}'; $s.Status -eq 'Valid' -and $s.SignerCertificate.Subject -like '*Tailscale*'"
    );
    let out = no_window(tokio::process::Command::new("powershell").args([
        "-NoProfile",
        "-Command",
        &script,
    ]))
    .output()
    .await?;
    let ok = String::from_utf8_lossy(&out.stdout).trim().eq_ignore_ascii_case("true");
    anyhow::ensure!(ok, "il pacchetto di Tailscale non ha una firma valida");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_users_cannot_break_out_of_the_root_script() {
        let s = daemon_install_script("/Users/l'altro/Falco.app/x; rm -rf /", "io");
        assert!(s.contains(r"'/Users/l'\''altro/Falco.app/x; rm -rf /'"));
        assert!(s.contains("--operator='io'"));
        let ps = windows_install_script(r"C:\Users\l'altro\t.msi");
        assert!(ps.contains(r"C:\Users\l''altro\t.msi"));
    }

    #[cfg(windows)]
    #[test]
    fn a_program_that_does_not_start_is_a_failure() {
        let code = |program: &str, args: &str| {
            let script = run_and_wait_script(program, args);
            let mut cmd = std::process::Command::new("powershell");
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
            cmd.output().unwrap().status.code()
        };
        assert_eq!(code("cmd", "/c exit 0"), Some(0));
        assert_eq!(code("cmd", "/c exit 7"), Some(7));
        assert_ne!(code("falco-che-non-esiste.exe", "x"), Some(0));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn root_script_and_plist_are_valid() {
        let run = |cmd: &str, args: &[&str]| {
            let out = std::process::Command::new(cmd).args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        };
        // Solo controllo di sintassi: non esegue nulla
        run("sh", &["-n", "-c", &daemon_install_script("/tmp/falco-net", "io")]);
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("d.plist");
        std::fs::write(&f, daemon_plist()).unwrap();
        run("plutil", &["-lint", f.to_str().unwrap()]);
    }
}
