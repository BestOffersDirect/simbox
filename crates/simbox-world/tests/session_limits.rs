use std::{io, time::Duration};

use simbox_world::{Event, FaultProxy, VirtualClock, fault_proxy::MAX_CONNECTIONS};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

async fn assert_closed(mut socket: TcpStream) {
    match socket.read(&mut [0]).await {
        Ok(n) => assert_eq!(n, 0),
        Err(e) => assert_eq!(e.kind(), io::ErrorKind::ConnectionReset),
    }
}

#[tokio::test]
async fn full_proxy_rejects_overflow_reuses_a_slot_and_shuts_down_active_sessions() -> io::Result<()>
{
    timeout(Duration::from_secs(5), async {
        let upstream = TcpListener::bind("127.0.0.1:0").await?;
        let proxy = FaultProxy::tcp(upstream.local_addr()?, 19, VirtualClock::new(0)).await?;
        let addr = proxy.local_addr();
        let control = proxy.control();
        let mut sessions = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            let client = TcpStream::connect(addr).await?;
            // An upstream accept confirms admission, unlike a completed client handshake.
            let (peer, _) = upstream.accept().await?;
            sessions.push((client, peer));
        }

        match TcpStream::connect(addr).await {
            Ok(overflow) => assert_closed(overflow).await,
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::ConnectionReset),
        }

        drop(sessions.pop());
        while !control
            .events_after(0)
            .iter()
            .any(|e| matches!(e.event, Event::TcpClosed { .. }))
        {
            tokio::task::yield_now().await;
        }
        let mut replacement = TcpStream::connect(addr).await?;
        let (mut peer, _) = upstream.accept().await?;
        replacement.write_all(b"x").await?;
        assert_eq!(peer.read_u8().await?, b'x');
        sessions.push((replacement, peer));

        proxy.shutdown().await;
        for (client, peer) in sessions {
            assert_closed(client).await;
            assert_closed(peer).await;
        }
        assert!(TcpStream::connect(addr).await.is_err());
        Ok(())
    })
    .await?
}
