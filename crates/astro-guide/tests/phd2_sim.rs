//! End-to-end: the real PHD2 client against the fake PHD2 server guiding the simulated mount.

use std::time::Duration;

use astro_devices::sim::{PointingMode, SimConfig, SimWorld};
use astro_guide::fake::FakePhd2;
use astro_guide::stats::GuideStats;
use astro_guide::{GuideError, Phd2Client, Phd2Event, Settle};

/// 2 s guide steps take 10 ms of wall-clock time.
const TIME_SCALE: f64 = 200.0;

fn quick_settle() -> Settle {
    Settle { pixels: 1.5, time: 4.0, timeout: 60.0 }
}

async fn setup() -> (std::sync::Arc<SimWorld>, FakePhd2, Phd2Client) {
    let world = SimWorld::new(SimConfig::redcat_d5600(64, 48, TIME_SCALE));
    let server = FakePhd2::start("127.0.0.1:0".parse().unwrap(), world.clone()).await.unwrap();
    let client = Phd2Client::connect(server.addr()).await.unwrap();
    (world, server, client)
}

async fn next_matching(
    rx: &mut tokio::sync::broadcast::Receiver<Phd2Event>,
    pred: impl Fn(&Phd2Event) -> bool,
) -> Phd2Event {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(ev) = rx.recv().await
                && pred(&ev)
            {
                return ev;
            }
        }
    })
    .await
    .expect("event did not arrive")
}

#[tokio::test(flavor = "multi_thread")]
async fn guide_dither_and_stop() {
    let (world, _server, client) = setup().await;
    assert_eq!(client.app_state().await.unwrap(), "Stopped");
    let scale = client.pixel_scale().await.unwrap().unwrap();
    assert!(scale > 3.0 && scale < 6.0, "SSAG on a 240 mm guide scope ≈ 4.5″/px, got {scale}");

    // Dithering before guiding is refused, as real PHD2 does.
    assert!(matches!(client.dither_and_settle(3.0, true, quick_settle()).await, Err(GuideError::Rpc { .. })));

    let mut events = client.subscribe();
    client.guide_and_settle(quick_settle(), false).await.unwrap();
    assert_eq!(client.app_state().await.unwrap(), "Guiding");
    assert_eq!(world.mode(), PointingMode::Guiding);

    // Guide steps flow and give a plausible RMS.
    let mut stats = GuideStats::new(50, Some(scale));
    for _ in 0..20 {
        if let Phd2Event::GuideStep(step) = next_matching(&mut events, |e| matches!(e, Phd2Event::GuideStep(_))).await {
            stats.push(&step);
        }
    }
    let rms = stats.rms().unwrap();
    assert!(rms.total_arcsec.unwrap() < 3.0, "simulated guiding should be sub-3″ RMS: {rms:?}");

    // RA-only dither moves the mount in x only.
    let before = world.dither_total();
    client.dither_and_settle(3.0, true, quick_settle()).await.unwrap();
    let after = world.dither_total();
    assert!((after.0 - before.0).abs() > 0.0, "RA moved");
    assert_eq!(after.1, before.1, "Dec untouched for an RA-only dither");

    client.stop_capture().await.unwrap();
    assert_eq!(client.app_state().await.unwrap(), "Stopped");
    assert_eq!(world.mode(), PointingMode::Tracking);
}

#[tokio::test(flavor = "multi_thread")]
async fn star_loss_is_reported_and_recovers() {
    let (world, server, client) = setup().await;
    client.guide_and_settle(quick_settle(), false).await.unwrap();
    let mut events = client.subscribe();

    server.inject_star_lost();
    next_matching(&mut events, |e| matches!(e, Phd2Event::StarLost { .. })).await;
    assert_eq!(client.app_state().await.unwrap(), "LostLock");
    assert_eq!(world.mode(), PointingMode::Tracking, "drift resumes while the star is lost");

    // A settle in progress fails while the star is gone.
    assert!(matches!(client.guide_and_settle(quick_settle(), false).await, Err(GuideError::Rpc { .. })));

    server.recover();
    next_matching(&mut events, |e| matches!(e, Phd2Event::AppState { state } if state == "Guiding")).await;
    assert_eq!(world.mode(), PointingMode::Guiding);
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_resume_and_unknown_method() {
    let (_world, _server, client) = setup().await;
    client.guide_and_settle(quick_settle(), false).await.unwrap();
    client.set_paused(true).await.unwrap();
    assert_eq!(client.app_state().await.unwrap(), "Paused");
    client.set_paused(false).await.unwrap();
    assert_eq!(client.app_state().await.unwrap(), "Guiding");
    let err = client.call("no_such_method", serde_json::json!([])).await.unwrap_err();
    assert!(matches!(err, GuideError::Rpc { code: -32601, .. }), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn connecting_to_nothing_fails_cleanly() {
    // Bind then drop to get a port nobody listens on.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    assert!(matches!(Phd2Client::connect(("127.0.0.1", port)).await, Err(GuideError::Connect(_))));
}

#[tokio::test]
async fn disconnect_is_observable() {
    let (_world, fake, client) = setup().await;
    assert!(client.is_connected());
    let mut watch = client.watch_connection();
    drop(fake);
    tokio::time::timeout(std::time::Duration::from_secs(5), watch.wait_for(|c| !*c))
        .await
        .expect("disconnect noticed within 5 s")
        .unwrap();
    assert!(!client.is_connected());
}
