// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod wait;

use futures_util::StreamExt;
use lautta_core::app::Core;
use lautta_core::index::sched::Conditions;
use lautta_core::locations::LocationRegistry;
use lautta_core::paths::AppPaths;
use std::sync::Arc;
use std::time::Duration;
use wait::eventually;
use zbus::connection::Builder;
use zbus::{Connection, Guid, MessageStream};

async fn fake_mce(start: bool) -> (Connection, Connection) {
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let server = Builder::unix_stream(a.into_std().unwrap())
        .server(Guid::generate())
        .p2p()
        .build();
    let client = Builder::unix_stream(b.into_std().unwrap()).p2p().build();
    let (server, client) = tokio::join!(server, client);
    let (server, client) = (server.unwrap(), client.unwrap());
    let calls = server.clone();
    tokio::spawn(async move {
        let mut stream = MessageStream::from(&calls);
        while let Some(Ok(msg)) = stream.next().await {
            let h = msg.header();
            if h.interface()
                .is_none_or(|i| i.as_str() != "com.nokia.mce.request")
            {
                continue;
            }
            match h.member().map(zbus::names::MemberName::as_str) {
                Some("get_psm_state") => calls.reply(&h, &start).await.unwrap(),
                Some("get_charger_state") => calls.reply(&h, &"off").await.unwrap(),
                Some("get_battery_level") => calls.reply(&h, &40i32).await.unwrap(),
                _ => {}
            }
        }
    });
    (server, client)
}

async fn emit<T: serde::Serialize + zbus::Type>(mce: &Connection, member: &str, on: T) {
    mce.emit_signal(
        None::<()>,
        "/com/nokia/mce/signal",
        "com.nokia.mce.signal",
        member,
        &on,
    )
    .await
    .unwrap();
}

async fn until(core: &Core, on: bool) {
    eventually(&format!("power save {on}"), || core.power_save() == on).await;
}

#[tokio::test]
async fn battery_saving_follows_mce() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(dir.path());
    let core = Core::open_with(paths.clone(), LocationRegistry::new(paths))
        .await
        .unwrap();
    let (mce, conn) = fake_mce(true).await;
    let task = tokio::spawn(lautta_core::powersave::follow_owned(conn, Arc::downgrade(&core)));
    until(&core, true).await;
    emit(&mce, "psm_state_ind", false).await;
    until(&core, false).await;
    emit(&mce, "other_ind", true).await;
    emit(&mce, "psm_state_ind", true).await;
    until(&core, true).await;
    drop(core);
    emit(&mce, "psm_state_ind", false).await;
    let ended = tokio::time::timeout(Duration::from_secs(10), task).await;
    assert!(ended.unwrap().unwrap().is_ok(), "ends once the app is gone");
}

#[tokio::test]
async fn without_mce_battery_saving_stays_off() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(dir.path());
    let core = Core::open_with(paths.clone(), LocationRegistry::new(paths))
        .await
        .unwrap();
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let server = Builder::unix_stream(a.into_std().unwrap())
        .server(Guid::generate())
        .p2p()
        .build();
    let client = Builder::unix_stream(b.into_std().unwrap()).p2p().build();
    let (server, client) = tokio::join!(server, client);
    let server = server.unwrap();
    drop(server);
    let err = lautta_core::powersave::follow_owned(client.unwrap(), Arc::downgrade(&core)).await;
    assert!(err.is_err());
    assert!(!core.power_save());
}

#[tokio::test]
async fn the_app_follows_battery_saving_on_the_bus_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(dir.path());
    let core = Core::open_with(paths.clone(), LocationRegistry::new(paths))
        .await
        .unwrap();
    let (_mce, conn) = fake_mce(true).await;
    lautta_core::powersave::spawn(&core, async { Ok(conn) });
    until(&core, true).await;
}

async fn until_index(core: &Core, what: &str, holds: impl Fn(Conditions) -> bool) {
    let index = core.index.as_ref().unwrap();
    eventually(&format!("search to see {what}"), || holds(index.conditions())).await;
}

#[tokio::test]
async fn search_follows_the_charger_and_battery_from_mce() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(dir.path());
    let core = Core::open_with(paths.clone(), LocationRegistry::new(paths))
        .await
        .unwrap();
    let (mce, conn) = fake_mce(false).await;
    let task = tokio::spawn(lautta_core::powersave::follow_charger(
        conn,
        Arc::downgrade(&core),
    ));
    until_index(&core, "off at 40 %", |c| !c.charging && c.battery == Some(40)).await;
    emit(&mce, "charger_state_ind", "on").await;
    until_index(&core, "the charger", |c| c.charging).await;
    emit(&mce, "battery_level_ind", 75i32).await;
    until_index(&core, "75 %", |c| c.battery == Some(75)).await;
    emit(&mce, "battery_level_ind", 140i32).await;
    until_index(&core, "an unknown level", |c| c.battery.is_none()).await;
    emit(&mce, "charger_state_ind", "off").await;
    until_index(&core, "the charger go", |c| !c.charging).await;
    drop(core);
    emit(&mce, "charger_state_ind", "on").await;
    let ended = tokio::time::timeout(Duration::from_secs(10), task).await;
    assert!(ended.unwrap().unwrap().is_ok(), "ends once the app is gone");
}

#[tokio::test]
async fn search_follows_the_charger_on_the_bus_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(dir.path());
    let core = Core::open_with(paths.clone(), LocationRegistry::new(paths))
        .await
        .unwrap();
    let (_mce, conn) = fake_mce(false).await;
    lautta_core::powersave::spawn_charger(&core, async { Ok(conn) });
    until_index(&core, "the battery at 40 %", |c| c.battery == Some(40)).await;
}

struct Bus {
    daemon: std::process::Child,
    address: String,
    _dir: tempfile::TempDir,
}

impl Drop for Bus {
    fn drop(&mut self) {
        self.daemon.kill().ok();
        self.daemon.wait().ok();
    }
}

fn private_bus() -> Bus {
    use std::io::BufRead;
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("bus.conf");
    std::fs::write(
        &config,
        format!(
            r#"<busconfig>
  <type>session</type>
  <listen>unix:dir={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>"#,
            dir.path().display()
        ),
    )
    .unwrap();
    let mut daemon = std::process::Command::new("dbus-daemon")
        .arg(format!("--config-file={}", config.display()))
        .args(["--nofork", "--print-address"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("dbus-daemon starts");
    let mut address = String::new();
    std::io::BufReader::new(daemon.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    Bus {
        daemon,
        address: address.trim().to_owned(),
        _dir: dir,
    }
}

async fn on_bus(bus: &Bus) -> Connection {
    Builder::address(bus.address.as_str()).build().await.unwrap()
}

fn answer_as_mce(mce: Connection) {
    tokio::spawn(async move {
        let mut stream = MessageStream::from(&mce);
        while let Some(Ok(msg)) = stream.next().await {
            let h = msg.header();
            if h.interface()
                .is_none_or(|i| i.as_str() != "com.nokia.mce.request")
            {
                continue;
            }
            match h.member().map(zbus::names::MemberName::as_str) {
                Some("get_psm_state") => mce.reply(&h, &false).await.unwrap(),
                Some("get_charger_state") => mce.reply(&h, &"off").await.unwrap(),
                Some("get_battery_level") => mce.reply(&h, &40i32).await.unwrap(),
                _ => {}
            }
        }
    });
}

#[tokio::test]
async fn on_the_bus_lautta_hears_only_the_mce_signals_it_uses_and_only_from_mce() {
    let bus = private_bus();
    let mce = on_bus(&bus).await;
    mce.request_name("com.nokia.mce").await.unwrap();
    answer_as_mce(mce.clone());
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(dir.path());
    let core = Core::open_with(paths.clone(), LocationRegistry::new(paths))
        .await
        .unwrap();
    let monitor = on_bus(&bus).await;
    monitor
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus.Monitoring"),
            "BecomeMonitor",
            &(Vec::<&str>::new(), 0u32),
        )
        .await
        .unwrap();
    let mut seen = MessageStream::from(&monitor);
    let app = on_bus(&bus).await;
    let name = app.unique_name().unwrap().to_string();
    tokio::spawn(lautta_core::powersave::follow_charger(
        app.clone(),
        Arc::downgrade(&core),
    ));
    tokio::spawn(lautta_core::powersave::follow_owned(
        app.clone(),
        Arc::downgrade(&core),
    ));
    until_index(&core, "off at 40 %", |c| !c.charging && c.battery == Some(40)).await;
    let mut rules = Vec::new();
    let mut asked = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while asked.len() < 2 {
            let Some(Ok(msg)) = seen.next().await else {
                panic!("the monitor stopped");
            };
            let h = msg.header();
            if h.sender().is_none_or(|s| s.as_str() != name) {
                continue;
            }
            match h.member().map(zbus::names::MemberName::as_str) {
                Some("AddMatch") => rules.push(msg.body().deserialize::<String>().unwrap()),
                Some(m @ ("get_psm_state" | "get_battery_level")) => asked.push(m.to_owned()),
                _ => {}
            }
        }
    })
    .await
    .expect("the monitor sees the app ask MCE");
    rules.retain(|r| r.contains("com.nokia.mce"));
    let mut members: Vec<String> = rules
        .iter()
        .map(|r| {
            assert!(r.contains("sender='com.nokia.mce'"), "{r}");
            let member = r.split("member='").nth(1).unwrap_or_else(|| panic!("{r}"));
            member.split('\'').next().unwrap().to_owned()
        })
        .collect();
    members.sort();
    assert_eq!(
        members,
        ["battery_level_ind", "charger_state_ind", "psm_state_ind"]
    );
    let forger = on_bus(&bus).await;
    emit(&forger, "charger_state_ind", "on").await;
    emit(&mce, "battery_level_ind", 75i32).await;
    until_index(&core, "75 % from MCE", |c| c.battery == Some(75)).await;
    emit(&mce, "battery_level_ind", 76i32).await;
    until_index(&core, "76 % from MCE", |c| c.battery == Some(76)).await;
    assert!(
        !core.index.as_ref().unwrap().conditions().charging,
        "a signal from anyone else is not heard"
    );
}
