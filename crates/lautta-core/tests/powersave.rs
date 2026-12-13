// SPDX-License-Identifier: LGPL-2.1-or-later

use futures_util::StreamExt;
use lautta_core::app::Core;
use lautta_core::index::sched::Conditions;
use lautta_core::locations::LocationRegistry;
use lautta_core::paths::AppPaths;
use std::sync::Arc;
use std::time::Duration;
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
            match h.member().map(|m| m.as_str()) {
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
    tokio::time::timeout(Duration::from_secs(10), async {
        while core.power_save() != on {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("power save never became {on}"));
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
    tokio::time::timeout(Duration::from_secs(10), async {
        while !holds(index.conditions()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("search never saw {what}"));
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
