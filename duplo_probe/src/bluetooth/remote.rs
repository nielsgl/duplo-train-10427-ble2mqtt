//! Opt-in controller for a fixed, already bonded train. No automatic pairing.
use super::{exchange, find, release, write};
use crate::protocol::{BACKWARD, FORWARD, HORN, STOP};
use crate::{Command, Options};
use anyhow::{Context, Result, bail, ensure};
use bluez_async::{BluetoothEvent, BluetoothSession, CharacteristicId, DeviceEvent, DeviceInfo};
use futures_util::StreamExt;
use serde::Deserialize;
use std::io::{self, BufRead};
use tokio::sync::mpsc;
use tokio::time::{Duration, Instant, sleep, sleep_until, timeout};

const SESSION: Duration = Duration::from_secs(15 * 60);
const RUN: Duration = Duration::from_secs(8);
const BRAKE: Duration = Duration::from_millis(1200);
const MAX_AGE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
enum Button {
    Play,
    Forward,
    Backward,
    Horn,
    Stop,
    End,
}

type Input = mpsc::Receiver<(Instant, Button)>;

pub async fn serve(options: &Options) -> Result<()> {
    let (tx, mut rx) = mpsc::channel(16);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            let Ok(key) = serde_json::from_str::<Button>(&line) else {
                eprintln!("Remote mode expects play, forward, backward, horn, stop or end");
                continue;
            };
            // Never drop a stop on a full channel. Discard excess non-stop input.
            let event = (Instant::now(), key);
            if matches!(key, Button::Stop | Button::End) {
                if tx.blocking_send(event).is_err() {
                    break;
                }
            } else if tx.try_send(event).is_err() {
                eprintln!("Dropped excess remote input");
            }
        }
    });
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    println!(
        "DUPLO remote {}. Idle. Send play to start a 15 minute session.",
        env!("CARGO_PKG_VERSION")
    );
    loop {
        tokio::select! {
            _ = term.recv() => return Ok(()),
            event = rx.recv() => match event {
                None => return Ok(()),
                Some((time, Button::Play)) if time.elapsed() < MAX_AGE => (),
                _ => { println!("Remote idle. Ignoring input."); continue; }
            },
        }
        let deadline = Instant::now() + SESSION;
        println!("PLAY looking for the configured bonded train");
        'playing: loop {
            let result = tokio::select! {
                biased;
                _ = term.recv() => return Ok(()),
                _ = sleep_until(deadline) => break,
                result = find(options, Command::Probe) => result,
            };
            if let Ok(Some((session, train))) = result {
                if train.paired
                    && train.bonded
                    && train.name.as_deref().map(str::trim) == Some("DUPLO Train")
                {
                    let mut moving = None;
                    let result = tokio::select! {
                        biased;
                        _ = term.recv() => None,
                        _ = sleep_until(deadline) => Some(Ok(())),
                        outcome = control(&session, &train, &mut rx, &mut moving) => Some(outcome),
                    };
                    if let Some(ch) = moving
                        && let Err(error) = send(&session, &ch, &STOP).await
                    {
                        eprintln!("STOP failed. Check the train immediately: {error:#}");
                    }
                    release(&session, &train).await;
                    match result {
                        None => return Ok(()),
                        Some(Ok(())) => break,
                        Some(Err(e)) => eprintln!("Remote disconnected: {e:#}"),
                    }
                } else {
                    eprintln!("Skipping device without matching train name and saved bond");
                }
            } else if let Err(e) = result {
                eprintln!("Waiting: {e:#}");
            }
            // Never play back commands from a previous connection.
            let retry = sleep(Duration::from_secs(1));
            tokio::pin!(retry);
            loop {
                tokio::select! {
                    _ = term.recv() => return Ok(()),
                    _ = &mut retry => break,
                    input = rx.recv() => match input {
                        None => return Ok(()),
                        Some((_, Button::End)) => break 'playing,
                        _ => println!("Ignored input while disconnected"),
                    }
                }
            }
        }
        println!("Remote idle. Session ended.");
    }
}

async fn send(session: &BluetoothSession, ch: &CharacteristicId, frame: &[u8]) -> Result<()> {
    timeout(Duration::from_millis(900), write(session, ch, frame))
        .await
        .context("BLE write timed out")?
}

#[derive(Clone, Copy, Debug)]
enum Motion {
    Idle,
    Running(Button, Instant),
    Braking(Button, Instant),
}

impl Motion {
    fn deadline(self) -> Option<Instant> {
        match self {
            Self::Idle => None,
            Self::Running(_, at) | Self::Braking(_, at) => Some(at),
        }
    }
}

async fn control(
    session: &BluetoothSession,
    train: &DeviceInfo,
    rx: &mut Input,
    moving: &mut Option<CharacteristicId>,
) -> Result<()> {
    let mut events = session.device_event_stream(&train.id).await?;
    timeout(
        Duration::from_secs(40),
        exchange(session, train, false, Command::Green),
    )
    .await??;
    let ch = session
        .get_service_characteristic_by_uuid(&train.id, super::SERVICE, super::CHARACTERISTIC)
        .await?
        .id;
    let info = session.get_device_info(&train.id).await?;
    ensure!(
        info.connected && info.bonded && info.paired && info.mac_address == train.mac_address,
        "Bond or link changed"
    );
    let ready = Instant::now();
    println!("DRIVE ready. Right forward, left backward, top horn, bottom stop.");
    let mut state = Motion::Idle;
    loop {
        let timer = async move {
            match state.deadline() {
                Some(at) => sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        // An input flood must not postpone the automatic stop.
        let key = if matches!(state, Motion::Running(_, until) if Instant::now() >= until) {
            Button::Stop
        } else {
            tokio::select! {
                biased;
                input = rx.recv() => {
                    let Some((at, mut button)) = input else { return Ok(()) };
                    if button == Button::End {return Ok(())}
                    // Prioritize a stop behind any burst of earlier presses.
                    let pending = rx.len();
                    for _ in 0..pending {
                        if let Ok((_, later)) = rx.try_recv() {
                            if later == Button::End {return Ok(())}
                            if later == Button::Stop {button = Button::Stop;}
                        }
                    }
                    if at < ready || (button != Button::Stop && at.elapsed() > MAX_AGE) {
                        println!("Ignored stale or pre-connection press"); continue;
                    }
                    button
                },
                _ = timer => match state {
                    Motion::Braking(key, _) => key,
                    _ => { println!("Automatic stop"); Button::Stop }
                },
                event = events.next() => match event {
                    None | Some(BluetoothEvent::Device {event: DeviceEvent::Connected{connected:false},..}) => bail!("Bluetooth link lost"),
                    _ => continue,
                },
            }
        };
        match key {
            Button::End | Button::Play => continue,
            Button::Stop => {
                send(session, &ch, &STOP).await?;
                state = Motion::Idle;
                *moving = None;
            }
            Button::Horn => send(session, &ch, &HORN).await?,
            Button::Forward | Button::Backward => {
                if let Motion::Running(current, _) = state {
                    if key == current {
                        continue;
                    }
                    send(session, &ch, &STOP).await?;
                    *moving = None;
                    state = Motion::Braking(key, Instant::now() + BRAKE);
                    println!("Stop before reversing");
                    continue;
                }
                if let Motion::Braking(_, until) = state
                    && Instant::now() < until
                {
                    state = Motion::Braking(key, until);
                    continue;
                }
                *moving = Some(ch.clone());
                let frame = if key == Button::Forward {
                    &FORWARD
                } else {
                    &BACKWARD
                };
                state = Motion::Running(key, Instant::now() + RUN);
                send(session, &ch, frame).await?;
            }
        }
        println!("DRIVE sent {key:?}");
    }
}
