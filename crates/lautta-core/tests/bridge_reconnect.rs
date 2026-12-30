// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod bridge_support;

use bridge_support::{eventually, quick_backoff, status, Rig, ACCOUNT};
use lautta_core::bridge::{BridgeClient, BridgeConfig, BridgeStatus};
use lautta_core::error::ErrorKind;
use lautta_core::provider::{Lane, Provider};
use lautta_core::vpath::VPath;
use netvfs_bridge_proto::fake::FakeBridge;
use netvfs_bridge_proto::WireNearby;
use std::time::Duration;
use tokio::time::{sleep, Instant};

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn gaps(rig: &Rig) -> Vec<Duration> {
    let times = rig.fake.accept_times();
    times.windows(2).map(|w| w[1].duration_since(w[0])).collect()
}

#[tokio::test]
async fn a_lost_connection_is_re_established() {
    let rig = Rig::ready_with(quick_backoff).await;
    rig.fake.put_file("account:1", b"f", b"x");
    let provider = rig.provider();
    rig.client.discover(true).await.unwrap();

    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    status(&rig.client, BridgeStatus::Reconnecting).await;
    assert_eq!(rig.client.locations().len(), 1);
    let e = provider
        .stat(&VPath::root(), true, Lane::Interactive)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::ConnectionLost);
    assert!(e.kind.is_transient(), "transfers wait and resume");

    rig.fake.set_accepting(true);
    status(&rig.client, BridgeStatus::Ready).await;
    assert_eq!(rig.fake.calls_of("Hello").len(), 2, "a new session");
    provider
        .stat(&VPath::root(), true, Lane::Interactive)
        .await
        .unwrap();

    rig.fake
        .set_nearby(vec![WireNearby {
            name: "NAS".into(),
            provider: "smb".into(),
            host: "nas".into(),
            port: 445,
        }])
        .await;
    eventually("nearby after the reconnect", || rig.client.nearby().len() == 1).await;
}

#[tokio::test]
async fn attempts_over_real_sockets_never_come_before_their_backoff() {
    let rig = Rig::ready_with(quick_backoff).await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    eventually("five attempts", || rig.fake.accept_times().len() >= 6).await;
    let g = gaps(&rig);
    for (got, want) in g.iter().zip([ms(50), ms(100), ms(200), ms(400), ms(750)]) {
        assert!(
            *got + ms(5) >= want,
            "attempt after {got:?}, wanted at least {want:?} ({g:?})"
        );
    }
    status(&rig.client, BridgeStatus::Unavailable).await;
    assert_eq!(rig.fake.accept_times().len(), 6, "no try after the last");
}

#[tokio::test]
async fn going_to_the_background_during_the_backoff_makes_no_more_attempts() {
    let rig = Rig::ready_with(quick_backoff).await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    eventually("two attempts", || rig.fake.accept_times().len() >= 3).await;
    rig.client.set_foreground(false);
    sleep(ms(200)).await;
    let settled = rig.fake.accept_times().len();
    sleep(ms(1000)).await;
    assert_eq!(
        rig.fake.accept_times().len(),
        settled,
        "nothing while in the background"
    );
}

#[tokio::test]
async fn a_poke_skips_the_remaining_wait() {
    let rig = Rig::ready_with(|mut c| {
        c.backoff = vec![secs(30)];
        c
    })
    .await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    status(&rig.client, BridgeStatus::Reconnecting).await;
    rig.fake.set_accepting(true);
    rig.client.poke();
    let t0 = Instant::now();
    status(&rig.client, BridgeStatus::Ready).await;
    assert!(t0.elapsed() < secs(5), "{:?}", t0.elapsed());
}

async fn lose_the_socket(rig: &mut Rig) {
    drop(rig.listener.take());
    rig.fake.disconnect_clients().await;
    status(&rig.client, BridgeStatus::Absent).await;
}

#[tokio::test]
async fn a_lost_bridge_whose_socket_is_gone_becomes_absent() {
    let mut rig = Rig::ready_with(quick_backoff).await;
    assert_eq!(rig.client.locations().len(), 1);
    lose_the_socket(&mut rig).await;
    assert!(rig.client.locations().is_empty());
}

async fn a_poke_once_netvfs_is_gone_tries_nothing(tune: fn(BridgeConfig) -> BridgeConfig) {
    let mut rig = Rig::ready_with(tune).await;
    lose_the_socket(&mut rig).await;
    let before = rig.client.connection_attempts();
    rig.client.poke();
    sleep(ms(300)).await;
    assert_eq!(rig.client.connection_attempts(), before);
}

#[tokio::test]
async fn a_poke_once_netvfs_is_gone_after_a_retry_tries_nothing() {
    a_poke_once_netvfs_is_gone_tries_nothing(quick_backoff).await;
}

#[tokio::test]
async fn a_poke_once_netvfs_is_gone_at_the_end_of_a_session_tries_nothing() {
    a_poke_once_netvfs_is_gone_tries_nothing(no_backoff).await;
}

#[tokio::test]
async fn a_socket_that_comes_back_is_found_without_polling() {
    let mut rig = Rig::ready_with(quick_backoff).await;
    lose_the_socket(&mut rig).await;
    rig.listen();
    status(&rig.client, BridgeStatus::Ready).await;
    assert_eq!(rig.client.locations().len(), 1);
}

#[tokio::test]
async fn a_socket_folder_that_comes_back_is_found_without_polling() {
    let rig = Rig::ready_with(quick_backoff).await;
    let dir = rig.paths.bridge_socket().parent().unwrap().to_path_buf();
    let away = rig.paths.data_dir().join("netvfs-away");
    std::fs::rename(&dir, &away).unwrap();
    rig.fake.disconnect_clients().await;
    status(&rig.client, BridgeStatus::Absent).await;
    std::fs::rename(&away, &dir).unwrap();
    status(&rig.client, BridgeStatus::Ready).await;
}

fn no_backoff(mut config: BridgeConfig) -> BridgeConfig {
    config.backoff = Vec::new();
    config
}

#[tokio::test]
async fn a_new_socket_folder_is_watched_for_its_socket() {
    let mut rig = Rig::ready_with(no_backoff).await;
    let dir = rig.paths.bridge_socket().parent().unwrap().to_path_buf();
    std::fs::rename(&dir, rig.paths.data_dir().join("netvfs-old")).unwrap();
    drop(rig.listener.take());
    rig.fake.disconnect_clients().await;
    status(&rig.client, BridgeStatus::Absent).await;

    let staged = rig.paths.data_dir().join("netvfs-new");
    rig.fake.set_accepting(false);
    let refusing = rig.fake.listen(&staged.join("bridge.sock")).unwrap();
    let before = rig.client.connection_attempts();
    std::fs::rename(&staged, &dir).unwrap();
    eventually("a try in the new folder", || {
        rig.client.connection_attempts() > before
    })
    .await;
    status(&rig.client, BridgeStatus::Absent).await;
    drop(refusing);

    rig.fake.set_accepting(true);
    let elsewhere = rig.paths.data_dir().join("bridge-elsewhere.sock");
    let _accepting = rig.fake.listen(&elsewhere).unwrap();
    std::fs::rename(&elsewhere, rig.paths.bridge_socket()).unwrap();
    status(&rig.client, BridgeStatus::Ready).await;
}

#[tokio::test]
async fn an_unavailable_bridge_whose_socket_goes_becomes_absent() {
    let mut rig = Rig::ready_with(quick_backoff).await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    status(&rig.client, BridgeStatus::Unavailable).await;
    assert_eq!(rig.client.locations().len(), 1);
    drop(rig.listener.take());
    status(&rig.client, BridgeStatus::Absent).await;
    assert!(rig.client.locations().is_empty());
}

#[tokio::test]
async fn a_restarted_bridge_is_found_after_the_last_try() {
    let mut rig = Rig::ready_with(quick_backoff).await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    status(&rig.client, BridgeStatus::Unavailable).await;
    assert_eq!(rig.fake.accept_times().len(), 6);
    drop(rig.listener.take());
    rig.fake.set_accepting(true);
    rig.listen();
    status(&rig.client, BridgeStatus::Ready).await;
}

fn refusing_socket_moved_in(rig: &Rig) -> impl Drop {
    rig.fake.set_accepting(false);
    let elsewhere = rig.paths.data_dir().join("bridge-new.sock");
    let listener = rig.fake.listen(&elsewhere).unwrap();
    std::fs::rename(&elsewhere, rig.paths.bridge_socket()).unwrap();
    listener
}

#[tokio::test]
async fn a_bridge_put_back_after_netvfs_was_removed_gets_every_try() {
    let mut rig = Rig::ready_with(quick_backoff).await;
    lose_the_socket(&mut rig).await;
    let before = rig.fake.accept_times().len();
    let _refusing = refusing_socket_moved_in(&rig);
    eventually("a first try and five retries", || {
        rig.fake.accept_times().len() >= before + 6
    })
    .await;
}

#[tokio::test]
async fn a_new_socket_once_lautta_stopped_trying_gets_every_try() {
    let mut rig = Rig::ready_with(quick_backoff).await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    status(&rig.client, BridgeStatus::Unavailable).await;
    let before = rig.fake.accept_times().len();
    drop(rig.listener.take());
    let _refusing = refusing_socket_moved_in(&rig);
    eventually("five tries", || rig.fake.accept_times().len() >= before + 5).await;
}

#[tokio::test]
async fn retry_once_lautta_stopped_trying_shows_that_it_tries_again() {
    let rig = Rig::ready_with(quick_backoff).await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    status(&rig.client, BridgeStatus::Unavailable).await;
    let mut seen = rig.client.watch_status();
    seen.borrow_and_update();
    rig.client.poke();
    tokio::time::timeout(secs(5), seen.changed())
        .await
        .expect("the try shows")
        .unwrap();
    status(&rig.client, BridgeStatus::Unavailable).await;
}

#[tokio::test]
async fn a_socket_without_a_bridge_behind_it_is_standalone_not_an_error() {
    let rig = Rig::ready_with(quick_backoff).await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    status(&rig.client, BridgeStatus::Reconnecting).await;
    assert!(rig.paths.bridge_socket().exists());

    let fresh = BridgeClient::start(bridge_support::config(&rig.paths)).unwrap();
    eventually("an attempt", || fresh.connection_attempts() >= 1).await;
    status(&fresh, BridgeStatus::Absent).await;
    assert!(fresh.locations().is_empty());
    let e = fresh
        .provider(ACCOUNT)
        .stat(&VPath::root(), true, Lane::Interactive)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::BridgeUnavailable);
    fresh.shutdown();
}

#[tokio::test]
async fn in_the_background_a_poke_never_looks_for_the_socket() {
    let home = tempfile::tempdir().unwrap();
    let paths = lautta_core::paths::AppPaths::new(home.path());
    std::fs::create_dir_all(paths.bridge_socket().parent().unwrap()).unwrap();
    let client = BridgeClient::start(bridge_support::config(&paths)).unwrap();
    eventually("a first look", || client.socket_looks() == 1).await;
    status(&client, BridgeStatus::Absent).await;
    client.set_foreground(false);
    let _listener = tokio::net::UnixListener::bind(paths.bridge_socket()).unwrap();
    client.poke();
    sleep(ms(300)).await;
    assert_eq!(client.socket_looks(), 1, "looked in the background");
    assert_eq!(client.connection_attempts(), 0);
    client.set_foreground(true);
    eventually("a look once back", || client.socket_looks() >= 2).await;
    eventually("a try once back", || client.connection_attempts() >= 1).await;
    client.shutdown();
}

#[tokio::test]
async fn a_silent_bridge_is_given_up_on_after_the_handshake_timeout() {
    let home = tempfile::tempdir().unwrap();
    let paths = lautta_core::paths::AppPaths::new(home.path());
    std::fs::create_dir_all(paths.bridge_socket().parent().unwrap()).unwrap();
    let listener = tokio::net::UnixListener::bind(paths.bridge_socket()).unwrap();
    let hold = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let mut config = bridge_support::config(&paths);
    config.handshake_timeout = Some(ms(300));
    config.backoff = Vec::new();
    let t0 = Instant::now();
    let client = BridgeClient::start(config).unwrap();
    status(&client, BridgeStatus::Connecting).await;
    status(&client, BridgeStatus::Absent).await;
    assert!(t0.elapsed() >= ms(295), "gave up after {:?}", t0.elapsed());
    assert_eq!(client.connection_attempts(), 1);
    client.shutdown();
    hold.abort();
}

#[tokio::test(start_paused = true)]
async fn the_default_schedule_is_1_2_4_8_15_then_it_waits() {
    let rig = Rig::ready_on_paused_clock().await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    rig.client.wait_status(|s| s == BridgeStatus::Reconnecting).await;
    let t0 = Instant::now();
    let before = rig.client.connection_attempts();

    for (k, due) in [1u64, 3, 7, 15, 30].into_iter().enumerate() {
        tokio::time::sleep_until(t0 + secs(due) - ms(100)).await;
        assert_eq!(
            rig.client.connection_attempts() - before,
            k as u64,
            "before {due} s"
        );
        tokio::time::sleep_until(t0 + secs(due) + ms(100)).await;
        assert_eq!(
            rig.client.connection_attempts() - before,
            k as u64 + 1,
            "after {due} s"
        );
    }
    sleep(secs(3600)).await;
    assert_eq!(
        rig.client.connection_attempts() - before,
        5,
        "no try after the last"
    );
    assert_eq!(rig.client.status(), BridgeStatus::Unavailable);
    rig.client.poke();
    sleep(ms(1)).await;
    assert_eq!(rig.client.connection_attempts() - before, 6, "a poke tries again");
    sleep(secs(3600)).await;
    assert_eq!(rig.client.connection_attempts() - before, 6, "once");
    rig.client.set_foreground(false);
    sleep(secs(1)).await;
    rig.client.set_foreground(true);
    rig.client.poke();
    sleep(ms(1)).await;
    assert_eq!(
        rig.client.connection_attempts() - before,
        7,
        "back in the foreground with a poke, one try"
    );
    sleep(secs(3600)).await;
    assert_eq!(rig.client.connection_attempts() - before, 7);
    assert_eq!(rig.client.status(), BridgeStatus::Unavailable);
}

#[tokio::test(start_paused = true)]
async fn a_first_contact_that_fails_is_tried_on_the_backoff_then_waits() {
    let fake = FakeBridge::new();
    fake.add_account(1, "fake", "Fake 1", "fake.example").await;
    fake.set_accepting(false);
    let rig = Rig::with_fake(fake, true, |c| c).await;
    eventually("the first attempt", || rig.client.connection_attempts() == 1).await;
    let t0 = Instant::now();
    for (k, due) in [1u64, 3, 7, 15, 30].into_iter().enumerate() {
        tokio::time::sleep_until(t0 + secs(due) - ms(100)).await;
        assert_eq!(rig.client.connection_attempts(), 1 + k as u64, "before {due} s");
        assert_eq!(rig.client.status(), BridgeStatus::Absent);
        tokio::time::sleep_until(t0 + secs(due) + ms(100)).await;
        assert_eq!(rig.client.connection_attempts(), 2 + k as u64, "after {due} s");
    }
    sleep(secs(3600)).await;
    assert_eq!(rig.client.connection_attempts(), 6, "no try after the last");
    assert!(rig.client.locations().is_empty());
}

#[tokio::test(start_paused = true)]
async fn after_a_reconnect_the_backoff_starts_over() {
    let rig = Rig::ready_on_paused_clock().await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    rig.client.wait_status(|s| s == BridgeStatus::Reconnecting).await;
    let lost = rig.client.connection_attempts();
    sleep(secs(16)).await;
    assert_eq!(
        rig.client.connection_attempts() - lost,
        4,
        "backoff grown to 15 s"
    );
    rig.fake.set_accepting(true);
    rig.client.wait_status(|s| s == BridgeStatus::Ready).await;

    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    rig.client.wait_status(|s| s == BridgeStatus::Reconnecting).await;
    let t0 = Instant::now();
    let before = rig.client.connection_attempts();
    tokio::time::sleep_until(t0 + secs(1) - ms(100)).await;
    assert_eq!(rig.client.connection_attempts(), before);
    tokio::time::sleep_until(t0 + secs(1) + ms(100)).await;
    assert_eq!(rig.client.connection_attempts(), before + 1, "first after 1 s");
    tokio::time::sleep_until(t0 + secs(3) - ms(100)).await;
    assert_eq!(rig.client.connection_attempts(), before + 1);
    tokio::time::sleep_until(t0 + secs(3) + ms(100)).await;
    assert_eq!(rig.client.connection_attempts(), before + 2, "then 2 s, not 15 s");
}

#[tokio::test(start_paused = true)]
async fn the_background_holds_every_attempt_on_a_paused_clock() {
    let rig = Rig::ready_on_paused_clock().await;
    rig.fake.set_accepting(false);
    rig.fake.disconnect_clients().await;
    rig.client.wait_status(|s| s == BridgeStatus::Reconnecting).await;
    rig.client.set_foreground(false);
    sleep(secs(1)).await;
    let held = rig.client.connection_attempts();
    sleep(secs(3600)).await;
    assert_eq!(rig.client.connection_attempts(), held);
    rig.client.set_foreground(true);
    sleep(ms(1)).await;
    assert_eq!(
        rig.client.connection_attempts(),
        held + 1,
        "an attempt at once, without the backoff"
    );
}
