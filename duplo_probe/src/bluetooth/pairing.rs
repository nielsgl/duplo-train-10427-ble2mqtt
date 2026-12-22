//! Keep the agent and Device1.Pair on one short-lived D-Bus connection.
//! bluez-async owns a separate, private connection for discovery and GATT.
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bluez_async::DeviceId;
use dbus::{
    Path,
    channel::{MatchingReceiver, Sender},
    message::MatchRule,
    nonblock::Proxy,
};

const AGENT: &str = "/duplo/probe/agent";
const MANAGER: &str = "org.bluez.AgentManager1";
const BUS: &str = "org.freedesktop.DBus";
const TIMEOUT: Duration = Duration::from_secs(5);

pub(super) async fn pair(id: &DeviceId, timeout: Duration) -> Result<()> {
    let (io, connection) = dbus_tokio::connection::new_system_sync()?;
    let request = async {
        let bus = Proxy::new(BUS, "/org/freedesktop/DBus", TIMEOUT, connection.clone());
        let (owner,): (String,) = bus.method_call(BUS, "GetNameOwner", ("org.bluez",)).await?;
        let target: Path<'static> = id.clone().into();
        let manager = Proxy::new(owner.clone(), "/org/bluez", TIMEOUT, connection.clone());
        let train = Proxy::new(owner.clone(), target.clone(), timeout, connection.clone());
        let rule = MatchRule::new_method_call()
            .with_strict_sender(owner)
            .with_interface("org.bluez.Agent1")
            .with_path(AGENT);
        let token = connection.start_receive(
            rule,
            Box::new(move |msg, conn| {
                let method = msg.member();
                let reply = match method.as_deref() {
                    Some("Release" | "Cancel") => msg.method_return(),
                    // Just Works only. Never confirm a number, supply a PIN,
                    // or authorize a service or a different device.
                    Some("RequestAuthorization")
                        if msg.read1::<Path>().is_ok_and(|path| path == target) =>
                    {
                        println!("PAIR authorized selected train");
                        msg.method_return()
                    }
                    _ => {
                        eprintln!("PAIR rejected unsupported agent request {method:?}");
                        msg.error(&"org.bluez.Error.Rejected".into(), c"Not authorized")
                    }
                };
                let _ = conn.send(reply);
                true
            }),
        );
        let agent = Path::from(AGENT);
        let (): () = manager
            .method_call(MANAGER, "RegisterAgent", (agent.clone(), "NoInputNoOutput"))
            .await
            .context("Cannot register temporary BlueZ pairing agent")?;
        println!("PAIR temporary agent registered");
        let result: Result<(), dbus::Error> =
            train.method_call("org.bluez.Device1", "Pair", ()).await;
        connection.stop_receive(token);
        let cleanup: Result<(), dbus::Error> = manager
            .method_call(MANAGER, "UnregisterAgent", (agent,))
            .await;
        if let Err(error) = cleanup {
            eprintln!("Unregistering agent failed, closing pairing connection: {error}");
        }
        result.context("Device1.Pair failed")
    };
    // No detached worker. A timeout or cancellation also drops the bus
    // connection and its agent registration.
    tokio::select! {
        result = request => result,
        error = io => bail!("Lost pairing connection: {error:?}"),
    }
}
