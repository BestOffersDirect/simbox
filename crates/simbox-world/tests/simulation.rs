//! Seeded network partition and repair control for the HTTP fault simulations.
use turmoil::net::UdpSocket;

#[test]
fn partition_drops_a_packet_and_repair_restores_delivery() -> turmoil::Result {
    let mut sim = turmoil::Builder::new().rng_seed(42).build();
    sim.host("receiver", || async {
        let socket = UdpSocket::bind("0.0.0.0:9000").await?;
        let mut packet = [0; 1];
        let (_, sender) = socket.recv_from(&mut packet).await?;
        socket.send_to(&packet, sender).await?;
        Ok(())
    });
    sim.client("sender", async {
        let socket = UdpSocket::bind("0.0.0.0:0").await?;
        turmoil::partition("sender", "receiver");
        socket.send_to(&[1], "receiver:9000").await?;
        turmoil::repair("sender", "receiver");
        socket.send_to(&[2], "receiver:9000").await?;
        let mut reply = [0; 1];
        socket.recv_from(&mut reply).await?;
        assert_eq!(reply, [2]);
        Ok(())
    });
    sim.run()
}
