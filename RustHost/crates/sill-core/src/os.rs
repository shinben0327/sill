//! Where the standard library differs between operating systems, for the few things core does
//! with files and sockets itself. The one module in core that says `cfg`: platform services (the
//! screen, input, the keychain) are each platform crate's, behind core's traits.
//!
//! - **Private files**: on Unix the store's directory is 0700 and its files 0600; on Windows a
//!   user's profile (`%APPDATA%`) is already theirs alone, and secrets are sealed by the platform
//!   ([`crate::store::Sealer`], DPAPI).
//! - **A connection's give-up time** (the Mac's `connectionDropTime`): `TCP_USER_TIMEOUT` on
//!   Linux; elsewhere TCP's keepalive alone, which ends a dead connection a little later.
//! - **Tailscale's local API**: tailscaled's Unix socket, or its named pipe on Windows.
//! - **The machine's name**: the kernel's host name on Linux, `COMPUTERNAME` on Windows.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};

/// Makes `dir` private to this user (0700 on Unix; already so on Windows).
pub fn make_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        fs::metadata(dir).map(|_| ())
    }
}

/// `options` for a file only this user may read (0600 on Unix).
pub fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600)
    }
    #[cfg(not(unix))]
    {
        options
    }
}

/// Ends a connection whose sent data goes unacknowledged for `after`, where the system can.
pub fn set_give_up_time(socket: &socket2::SockRef<'_>, after: Duration) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let _ = socket.set_tcp_user_timeout(Some(after));
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (socket, after);
    }
}

/// The system's name, for a host with no name of its own.
pub const SYSTEM_NAME: &str = if cfg!(windows) { "Windows" } else { "Linux" };

/// This machine's name, when the system says: on Windows its DNS host name as Settings shows it
/// ("Studio-PC", where `COMPUTERNAME` says "STUDIO-PC").
pub fn host_name() -> Option<String> {
    #[cfg(windows)]
    {
        hostname::get().ok().and_then(|h| h.into_string().ok()).or_else(|| std::env::var("COMPUTERNAME").ok())
    }
    #[cfg(not(windows))]
    {
        fs::read_to_string("/proc/sys/kernel/hostname").ok().or_else(|| std::env::var("HOSTNAME").ok())
    }
}

/// A byte stream both ways.
pub trait Duplex: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Duplex for T {}

/// tailscaled's Unix socket.
#[cfg(unix)]
pub const TAILSCALED_LOCAL_API: &str = "/run/tailscale/tailscaled.sock";
/// tailscaled's named pipe.
#[cfg(windows)]
pub const TAILSCALED_LOCAL_API: &str = r"\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled";

/// A connection to Tailscale's local API, when tailscaled runs.
#[allow(clippy::unused_async)] // only the Unix socket's connect awaits
pub async fn tailscale_local_api() -> Option<Box<dyn Duplex>> {
    #[cfg(unix)]
    {
        tokio::net::UnixStream::connect(TAILSCALED_LOCAL_API).await.ok().map(|s| Box::new(s) as Box<dyn Duplex>)
    }
    #[cfg(windows)]
    {
        tokio::net::windows::named_pipe::ClientOptions::new()
            .open(TAILSCALED_LOCAL_API)
            .ok()
            .map(|s| Box::new(s) as Box<dyn Duplex>)
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}
