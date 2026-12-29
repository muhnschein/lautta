// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod bridge_support;

use bridge_support::{eventually, status, Rig};
use lautta_core::bridge::{BridgeStatus, Level};
use lautta_core::provider::{no_progress, Lane, Provider, WriteOptions};
use lautta_core::vpath::VPath;
use netvfs_bridge_proto::fake::Consent;
use std::fs::File;
use std::io::Write;
use std::time::Duration;

#[tokio::test]
async fn a_late_location_list_does_not_resurrect_a_withdrawn_consent() {
    let rig = Rig::ready().await;
    rig.fake.set_consent(Consent::Unknown).await;
    status(&rig.client, BridgeStatus::ConsentUnknown).await;

    rig.fake.set_latency(Duration::from_millis(300));
    let replies = rig.fake.location_replies();
    let asked = rig.fake.calls_of("ListLocations").len();
    rig.fake.set_consent(Consent::Allowed(Level::Full)).await;
    eventually("the list asked for", || {
        rig.fake.calls_of("ListLocations").len() > asked
    })
    .await;
    rig.fake.set_consent(Consent::Unknown).await;
    eventually("the late list", || rig.fake.location_replies() > replies).await;
    rig.fake.set_latency(Duration::ZERO);
    rig.provider()
        .stat(&VPath::root(), false, Lane::Interactive)
        .await
        .ok();
    status(&rig.client, BridgeStatus::ConsentUnknown).await;
    assert!(
        rig.client.locations().is_empty(),
        "nothing is shown without consent"
    );
}

fn descriptors_on_pipe(inode: u64) -> usize {
    let want = format!("pipe:[{inode}]");
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|e| std::fs::read_link(e.ok()?.path()).ok())
        .filter(|target| target.to_string_lossy() == want)
        .count()
}

#[tokio::test]
async fn the_apps_copy_of_the_descriptor_is_closed_once_the_bridge_has_it() {
    let rig = Rig::ready().await;
    let (reader, writer) = rustix::pipe::pipe().unwrap();
    let inode = rustix::fs::fstat(&reader).unwrap().st_ino;
    let provider = rig.provider();
    let opts = WriteOptions {
        size: Some(100),
        ..WriteOptions::default()
    };
    let target = VPath::parse(b"held.bin").unwrap();
    let upload = provider.upload_from(reader, &target, opts, no_progress());
    let check = async {
        eventually("the job to start", || !rig.fake.calls_of("Upload").is_empty()).await;
        eventually("the app's copy to be closed", || descriptors_on_pipe(inode) <= 2).await;
        File::from(writer).write_all(b"abc").unwrap();
    };
    let (result, ()) = tokio::join!(upload, check);
    result.unwrap();
    assert_eq!(rig.fake.file("account:1", b"held.bin").unwrap(), b"abc");
}

#[tokio::test]
async fn an_open_dropped_while_the_bridge_answers_closes_its_handle() {
    let rig = Rig::ready().await;
    rig.fake.put_file("account:1", b"v.bin", b"0123456789");
    let provider = rig.provider();
    provider.refresh_capabilities().await.unwrap();
    rig.fake.hold_calls(true);
    let open = tokio::spawn(async move {
        provider
            .open_read(&VPath::parse(b"v.bin").unwrap(), Lane::Interactive)
            .await
            .map(|_| ())
    });
    eventually("the open to reach the bridge", || {
        !rig.fake.calls_of("OpenRead").is_empty()
    })
    .await;
    open.abort();
    assert!(open.await.unwrap_err().is_cancelled());
    rig.fake.hold_calls(false);
    eventually("the orphaned handle to close", || {
        rig.fake.calls_of("Close").len() == 1
    })
    .await;
    assert_eq!(rig.fake.open_handles(), 0);
}

#[tokio::test]
async fn a_read_dropped_while_its_lost_handle_reopens_leaves_no_handle_open() {
    let rig = Rig::ready().await;
    rig.fake.put_file("account:1", b"v.bin", b"0123456789");
    let provider = rig.provider();
    let handle = provider
        .open_read(&VPath::parse(b"v.bin").unwrap(), Lane::Interactive)
        .await
        .unwrap();
    assert_eq!(handle.read_at(0, 1).await.unwrap(), b"0");
    rig.fake.lose_server_connections();
    rig.fake.set_latency(Duration::from_millis(300));
    let handle = std::sync::Arc::new(handle);
    let read = tokio::spawn({
        let handle = std::sync::Arc::clone(&handle);
        async move { handle.read_at(1, 4).await.map(|_| ()) }
    });
    eventually("the reopen to reach the bridge", || {
        rig.fake.calls_of("OpenRead").len() == 2
    })
    .await;
    read.abort();
    assert!(read.await.unwrap_err().is_cancelled());
    drop(handle);
    rig.fake.set_latency(Duration::ZERO);
    eventually("both handles to close", || rig.fake.calls_of("Close").len() == 2).await;
    assert_eq!(rig.fake.open_handles(), 0);
}
