//! Trasporto IPC: named pipe con ACL del solo utente (Windows), socket `0600` (macOS).

use std::io;

use interprocess::local_socket::tokio::Stream;
use interprocess::local_socket::tokio::prelude::*;
use interprocess::local_socket::{
    GenericFilePath, GenericNamespaced, ListenerOptions, Name, ToFsName, ToNsName,
};

use crate::endpoint::{IpcEndpoint, ipc_endpoint};

pub use interprocess::local_socket::tokio::{Listener, Stream as IpcStream};

pub type RecvHalf = tokio::io::ReadHalf<Stream>;
pub type SendHalf = tokio::io::WriteHalf<Stream>;

fn name(ep: &IpcEndpoint) -> io::Result<Name<'static>> {
    match ep {
        IpcEndpoint::Namespaced(s) => s.clone().to_ns_name::<GenericNamespaced>(),
        IpcEndpoint::Path(p) => p.clone().to_fs_name::<GenericFilePath>(),
    }
}

/// Crea il listener del core. Fallisce se un altro core è già in ascolto.
pub fn listen() -> io::Result<Listener> {
    listen_at(&ipc_endpoint())
}

fn listen_at(ep: &IpcEndpoint) -> io::Result<Listener> {
    let opts = ListenerOptions::new().name(name(ep)?);

    #[cfg(windows)]
    let opts = {
        use interprocess::os::windows::local_socket::ListenerOptionsExt;
        use interprocess::os::windows::security_descriptor::SecurityDescriptor;
        // Accesso completo solo a SYSTEM e al proprietario (l'utente che avvia il core)
        let sddl = widestring::U16CString::from_str("D:P(A;;GA;;;SY)(A;;GA;;;OW)")
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        opts.security_descriptor(SecurityDescriptor::deserialize(&sddl)?)
    };

    #[cfg(unix)]
    let opts = {
        if let IpcEndpoint::Path(p) = ep {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir)?;
            }
            remove_stale_socket(p)?;
        }
        opts.reclaim_name(true)
    };

    let listener = opts.create_tokio()?;
    // I permessi si mettono sul file e non con `ListenerOptions::mode`: quello usa `fchmod` sul
    // socket, che macOS rifiuta (`Unsupported`), e il core restava acceso senza IPC
    #[cfg(unix)]
    if let IpcEndpoint::Path(p) = ep {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(listener)
}

/// Un core chiuso male (crash, `process::exit`) lascia il file del socket e il successivo
/// fallirebbe con «indirizzo già in uso». Si toglie solo se nessuno risponde.
#[cfg(unix)]
fn remove_stale_socket(path: &std::path::Path) -> io::Result<()> {
    match std::os::unix::net::UnixStream::connect(path) {
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => std::fs::remove_file(path),
        _ => Ok(()),
    }
}

/// Connessione al core in esecuzione.
pub async fn connect() -> io::Result<Stream> {
    Stream::connect(name(&ipc_endpoint())?).await
}

/// Divide uno stream in lettura e scrittura.
pub fn split(stream: Stream) -> (RecvHalf, SendHalf) {
    tokio::io::split(stream)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn socket_is_private_and_survives_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.sock");
        let ep = IpcEndpoint::Path(path.clone());
        // File lasciato da un core chiuso male: la chiusura del listener di std non lo toglie
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());

        let listener = listen_at(&ep).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(Stream::connect(name(&ep).unwrap()).await.is_ok());

        // Un core vivo non si scalza
        assert!(listen_at(&ep).is_err());
        assert!(path.exists());
        drop(listener);
        assert!(!path.exists());
    }
}
