//! The driver talks through [`genspark_firmware::Central`] to a simulated
//! recorder that plays the board. It needs neither Renode nor firmware.

mod common;

use common::{Bench, client, peer::Peer};
use futures_lite::future::block_on;
use genspark_simulator::{Options, TEST_AES_KEY_HEX, TEST_APP_KEY};

async fn bench() -> Bench<Peer> {
    let (peer, central) = Peer::start(Options::default(), 251);
    let client = client(&central, TEST_APP_KEY.into(), TEST_AES_KEY_HEX.into());
    Bench::new(client, central, peer).await
}

#[test]
fn a_recording_streams_and_copies_and_the_link_opens_again() {
    block_on(async {
        let bench = bench().await;
        bench
            .a_recording_streams_and_copies_and_the_link_opens_again()
            .await;
    });
}

#[test]
fn a_recording_goes_on_without_a_link() {
    block_on(async { bench().await.a_recording_goes_on_without_a_link().await });
}

#[test]
fn a_halted_recorder_is_silent() {
    block_on(async { bench().await.a_halted_recorder_is_silent().await });
}

#[test]
fn the_button_starts_and_stops_a_recording() {
    block_on(async {
        bench()
            .await
            .the_button_starts_and_stops_a_recording()
            .await;
    });
}
