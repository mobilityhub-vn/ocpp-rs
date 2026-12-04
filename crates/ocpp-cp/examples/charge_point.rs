//! Run the Charge Point simulator against a CSMS for one short charging session.
//!
//! Connects to `<url>/ocpp/<id>`, boots, authorizes the tag, starts a
//! transaction on connector 1, lets it run, stops it with a simulated energy
//! reading, and disconnects. Periodic meter values go out every 5 seconds while
//! the transaction runs (`MeterValues` on 1.6J, `TransactionEvent(Updated)` on
//! 2.0.1).
//!
//! Start a CSMS first, for example the demo one in `ocpp-transport`:
//!
//! ```text
//! cargo run -p mobilityhub-ocpp-transport --example csms -- --version 1.6 --listen 127.0.0.1:9000
//! cargo run -p mobilityhub-ocpp-cp --example charge_point -- --url ws://127.0.0.1:9000 --id CP001 --version 1.6
//! ```
//!
//! Options: `--url` (default `ws://127.0.0.1:9000`), `--id` (`CP001`),
//! `--version` (`1.6` or `2.0.1`, default `1.6`), `--tag` (`DEMO-TAG`),
//! `--seconds` (how long the transaction runs, default `12`).

use std::time::Duration;

use anyhow::{bail, Context, Result};
use ocpp_cp::{ChargePoint, ChargePointConfig};
use ocpp_types::common::{AuthorizationStatus, Reason};
use ocpp_types::{ConnectorId, OcppVersion};

struct Args {
    url: String,
    id: String,
    version: OcppVersion,
    tag: String,
    seconds: u64,
}

fn usage() -> ! {
    eprintln!(
        "usage: charge_point [--url WS_URL] [--id CHARGE_POINT_ID] [--version 1.6|2.0.1] \
         [--tag ID_TAG] [--seconds N]"
    );
    std::process::exit(2);
}

fn parse_args() -> Args {
    let mut args = Args {
        url: "ws://127.0.0.1:9000".to_string(),
        id: "CP001".to_string(),
        version: OcppVersion::V16J,
        tag: "DEMO-TAG".to_string(),
        seconds: 12,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().unwrap_or_else(|| usage());
        match flag.as_str() {
            "--url" => args.url = value(),
            "--id" => args.id = value(),
            "--version" => {
                args.version = match value().as_str() {
                    "1.6" | "1.6J" | "ocpp1.6" => OcppVersion::V16J,
                    "2.0.1" | "ocpp2.0.1" => OcppVersion::V201,
                    _ => usage(),
                }
            }
            "--tag" => args.tag = value(),
            "--seconds" => args.seconds = value().parse().unwrap_or_else(|_| usage()),
            _ => usage(),
        }
    }
    args
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = parse_args();

    // `for_version` keeps `protocol_version` and the offered WebSocket
    // subprotocol in step. `ChargePointConfig` is `#[non_exhaustive]`: start
    // from it and set the fields you need.
    let mut config = ChargePointConfig::for_version(args.version);
    config.charge_point_id = args.id.clone();
    config.central_system_url = args.url.clone();
    config.connector_count = 1;
    config.meter_values_interval = 5;
    let cp = ChargePoint::new(config).context("invalid charge point configuration")?;

    println!(
        "connecting {} to {}/ocpp/{} ({:?})",
        args.id, args.url, args.id, args.version
    );
    cp.connect()
        .await
        .context("could not connect and boot; is a CSMS listening for this OCPP version?")?;
    println!("booted");

    // Authorize the tag before starting. `authorize` sends the 1.6J `Authorize` on a
    // 1.6J station and the 2.0.1 `Authorize` (the tag as an `idToken`) on a 2.0.1 one,
    // and answers in the 1.6J `IdTagInfo` shape on both; `authorize_v201` is the call
    // for the full 2.0.1 answer.
    let info = cp.authorize(&args.tag).await?;
    println!("authorize {}: {:?}", args.tag, info.status);
    if info.status != AuthorizationStatus::Accepted {
        cp.disconnect().await?;
        bail!("tag {} was not accepted", args.tag);
    }

    let connector = ConnectorId::new(1)?;
    let transaction_id = cp.start_transaction(connector, &args.tag, 0).await?;
    println!("transaction {transaction_id} started on connector 1");

    tokio::time::sleep(Duration::from_secs(args.seconds)).await;

    // A 7.4 kW AC session for `seconds`, in Wh.
    let energy_wh = i32::try_from(args.seconds * 7_400 / 3_600).unwrap_or(i32::MAX);
    cp.stop_transaction(transaction_id, energy_wh, Reason::Local)
        .await?;
    println!("transaction {transaction_id} stopped at {energy_wh} Wh");

    cp.disconnect().await?;
    println!("disconnected");
    Ok(())
}
