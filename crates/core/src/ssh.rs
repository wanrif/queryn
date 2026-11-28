//! Shared managed OpenSSH local port-forwarding tunnel (`ssh -N -L ...`)
//! used by both PostgreSQL and MySQL/MariaDB drivers.

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::{QuerynError, Result, SshTunnelConfig};

/// Live SSH port-forwarding process that terminates cleanly on `Drop`.
pub struct SshTunnelGuard {
    local_port: u16,
    child: Child,
}

impl SshTunnelGuard {
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Start an SSH local port forward to `remote_host:remote_port` and wait until the local
    /// listener is accepting connections.
    pub async fn start(
        ssh: &SshTunnelConfig,
        remote_host: &str,
        remote_port: u16,
    ) -> Result<Self> {
        let ssh_host = ssh.host.trim().to_string();
        let ssh_user = ssh.username.trim().to_string();
        if ssh_host.is_empty() || ssh_user.is_empty() {
            return Err(QuerynError::InvalidConfig(
                "SSH tunnel host and username are required when SSH tunnel is enabled.".into(),
            ));
        }
        let ssh_port = ssh.effective_port();
        let key_path = ssh
            .private_key_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let r_host = remote_host.to_string();

        tokio::task::spawn_blocking(move || {
            let listener = TcpListener::bind("127.0.0.1:0")
                .map_err(|e| QuerynError::Connection(format!("allocate local SSH port: {e}")))?;
            let local_port = listener
                .local_addr()
                .map_err(|e| QuerynError::Connection(format!("read local SSH port: {e}")))?
                .port();
            drop(listener);

            let forward_spec = format!("127.0.0.1:{local_port}:{r_host}:{remote_port}");
            let mut cmd = Command::new("ssh");
            cmd.args([
                "-N",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-p",
                &ssh_port.to_string(),
                "-L",
                &forward_spec,
            ]);
            if let Some(ref key) = key_path {
                cmd.args(["-i", key]);
            }
            cmd.arg(format!("{ssh_user}@{ssh_host}"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());

            let mut child = cmd.spawn().map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    QuerynError::Connection(
                        "OpenSSH client (`ssh`) not found on PATH. Install OpenSSH to use SSH tunnels."
                            .into(),
                    )
                } else {
                    QuerynError::Connection(format!("failed to start SSH tunnel: {e}"))
                }
            })?;

            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                if let Ok(Some(status)) = child.try_wait() {
                    let mut stderr = String::new();
                    if let Some(mut err_pipe) = child.stderr.take() {
                        use std::io::Read as _;
                        let _ = err_pipe.read_to_string(&mut stderr);
                    }
                    let msg = stderr.trim();
                    return Err(QuerynError::Connection(if msg.is_empty() {
                        format!("SSH tunnel exited early ({status})")
                    } else {
                        format!("SSH tunnel failed: {msg}")
                    }));
                }
                if std::net::TcpStream::connect(("127.0.0.1", local_port)).is_ok() {
                    return Ok(Self { local_port, child });
                }
                std::thread::sleep(Duration::from_millis(80));
            }

            let _ = child.kill();
            let _ = child.wait();
            Err(QuerynError::Connection(
                "Timed out waiting for SSH tunnel to open local port forward.".into(),
            ))
        })
        .await
        .map_err(|e| QuerynError::Connection(format!("SSH tunnel task failed: {e}")))?
    }
}

impl Drop for SshTunnelGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
