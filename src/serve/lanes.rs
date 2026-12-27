//! The runtimes connections are spread over: one per worker in production, one
//! per two workers where those fill the machine (`net_runtimes`).
//!
//! One runtime for every connection has a ceiling. A worker answers from its
//! own thread, outside the runtime, so each answer goes through the runtime's
//! one injection queue, behind a lock every core fights for. On 64 cores that
//! stopped `soli serve` near 290,000 requests a second with cores left idle.
//! A lane is a runtime of its own, with its own listener: the answers of its
//! connections go through its queue and wake its thread only.
//!
//! The requests of every lane still go to the one queue the workers share: a
//! request never waits behind a busy worker while another is free.
//!
//! A lane is a multi-thread runtime of one thread, not a current-thread one:
//! `block_in_place` works there, and hands its other connections to another
//! thread while one of them blocks.

use std::net::SocketAddr;

use tokio::net::TcpListener;
use tokio::runtime::{Builder, Handle, Runtime};

/// Blocking threads (file reads, gzip) for each of `count` lanes: together,
/// tokio's own limit for one runtime.
pub(super) fn blocking_threads(count: usize) -> usize {
    (512 / count).max(8)
}

/// Start `count` runtimes, or as many as the system gives. None for a count of
/// one: the connections then stay on the server's main runtime.
///
/// Linux only: elsewhere the kernel does not share the connections of a port
/// out between its listeners.
pub(super) fn start(count: usize) -> Vec<Runtime> {
    let mut runtimes = Vec::new();
    if count < 2 || !cfg!(target_os = "linux") {
        return runtimes;
    }
    for _ in 0..count {
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(blocking_threads(count))
            .thread_name("soli-net")
            .enable_all()
            .build();
        match runtime {
            Ok(runtime) => runtimes.push(runtime),
            Err(e) => {
                eprintln!(
                    "[serve] {} network runtimes, not {count}: {e}",
                    runtimes.len()
                );
                break;
            }
        }
    }
    runtimes
}

/// A listener of a port, and the runtime its connections live on.
pub(super) struct Listener {
    pub runtime: Handle,
    pub socket: TcpListener,
}

/// Listen on `addr`, once per lane, or once on the current runtime without
/// lanes. Fails with `AddrInUse` when anybody listens there, this program
/// included.
pub(super) async fn listen(addr: SocketAddr, lanes: &[Handle]) -> std::io::Result<Vec<Listener>> {
    #[cfg(target_os = "linux")]
    if !lanes.is_empty() {
        match listen_on_each(addr, lanes) {
            Ok(listeners) => return Ok(listeners),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return Err(e),
            // A kernel, or a sandbox, that has no shared ports.
            Err(e) => eprintln!("[serve] one listener for every connection: {e}"),
        }
    }
    let _ = lanes;
    Ok(vec![Listener {
        runtime: Handle::current(),
        socket: TcpListener::bind(addr).await?,
    }])
}

/// The kernel shares the connections of a port out between the sockets that
/// asked for it (`SO_REUSEPORT`). The first one asks once it is bound: bound
/// as any other socket, it fails when the port is taken, where two servers of
/// one user that both asked before would share the port in silence.
#[cfg(target_os = "linux")]
fn listen_on_each(addr: SocketAddr, lanes: &[Handle]) -> std::io::Result<Vec<Listener>> {
    use tokio::net::TcpSocket;

    let socket = |addr: SocketAddr, shares: bool| {
        let socket = if addr.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        socket.set_reuseaddr(true)?;
        if shares {
            socket.set_reuseport(true)?;
        }
        socket.bind(addr)?;
        std::io::Result::Ok(socket)
    };
    let first = socket(addr, false)?;
    first.set_reuseport(true)?;
    // The port the kernel chose, when `addr` leaves it the choice.
    let addr = first.local_addr()?;
    let mut sockets = vec![first];
    for _ in 1..lanes.len() {
        sockets.push(socket(addr, true)?);
    }
    lanes
        .iter()
        .zip(sockets)
        .map(|(runtime, socket)| {
            let _registers_with = runtime.enter();
            Ok(Listener {
                runtime: runtime.clone(),
                socket: socket.listen(1024)?,
            })
        })
        .collect()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use std::time::Duration;

    type Outcome = Result<(), Box<dyn std::error::Error>>;

    fn local(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[test]
    fn every_lane_listens_on_the_port_and_takes_its_connections() -> Outcome {
        let lanes = start(4);
        let handles: Vec<_> = lanes.iter().map(|l| l.handle().clone()).collect();
        let main = Builder::new_current_thread().enable_all().build()?;
        main.block_on(async {
            let listeners = listen(local(0), &handles).await?;
            assert_eq!(listeners.len(), 4);
            let port = listeners[0].socket.local_addr()?.port();
            let (took, mut taken) = tokio::sync::mpsc::unbounded_channel();
            for (i, Listener { runtime, socket }) in listeners.into_iter().enumerate() {
                assert_eq!(socket.local_addr()?.port(), port);
                let took = took.clone();
                runtime.spawn(async move {
                    while socket.accept().await.is_ok() && took.send(i).is_ok() {}
                });
            }
            let mut seen = [0; 4];
            for _ in 0..200 {
                let _client = tokio::net::TcpStream::connect(local(port)).await?;
                let lane = tokio::time::timeout(Duration::from_secs(5), taken.recv()).await?;
                seen[lane.ok_or("no lane took it")?] += 1;
            }
            assert!(seen.iter().all(|n| *n > 0), "{seen:?}");
            Outcome::Ok(())
        })?;
        lanes.into_iter().for_each(Runtime::shutdown_background);
        Ok(())
    }

    /// The sockets of a group accept company: another server of the same user
    /// must not become part of it.
    #[test]
    fn a_port_that_lanes_listen_on_is_taken() -> Outcome {
        let lanes = start(2);
        let handles: Vec<_> = lanes.iter().map(|l| l.handle().clone()).collect();
        let main = Builder::new_current_thread().enable_all().build()?;
        main.block_on(async {
            let first = listen(local(0), &handles).await?;
            let taken = first[0].socket.local_addr()?;
            for others in [&handles[..], &[]] {
                let refused = listen(taken, others).await.err().map(|e| e.kind());
                assert_eq!(refused, Some(ErrorKind::AddrInUse));
            }
            Outcome::Ok(())
        })?;
        lanes.into_iter().for_each(Runtime::shutdown_background);
        Ok(())
    }

    #[tokio::test]
    async fn one_runtime_is_the_one_that_is_there() -> Outcome {
        assert!(start(1).is_empty());
        let listeners = listen(local(0), &[]).await?;
        assert_eq!(listeners.len(), 1);
        assert_eq!(listeners[0].runtime.id(), Handle::current().id());
        Ok(())
    }
}
