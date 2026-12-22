//! Opt-in controller for a fixed, already bonded train. No automatic pairing.
use super::{exchange, find, release, write};
use crate::protocol::{BACKWARD, FORWARD, HORN, STOP};
use crate::protocol::{
    SPEED_REQUEST, SPEED_SUBSCRIBE, SWITCH_OFF, WILL_SWITCH_OFF, frames, moving as speed_motion,
};
use crate::{Command, Options};
use anyhow::{Context, Result, bail, ensure};
use bluez_async::{
    BluetoothEvent, BluetoothSession, CharacteristicEvent, CharacteristicId, DeviceEvent,
    DeviceInfo,
};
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
    let auto = options.auto_connect;
    let (tx, mut rx) = mpsc::channel(16);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            let Ok(key) = serde_json::from_str::<Button>(&line) else {
                eprintln!("Remote mode expects play, forward, backward, horn, stop or end");
                continue;
            };
            // A leftover timed script must not disarm automatic control or
            // consume a simultaneous button press.
            if auto && matches!(key, Button::Play | Button::End) {
                continue;
            }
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
    let idle_limit = auto.then(|| Duration::from_secs(options.idle_minutes * 60));
    if auto {
        println!(
            "DUPLO remote {}. Automatic connection, idle shutdown after {} min.",
            env!("CARGO_PKG_VERSION"),
            options.idle_minutes
        );
    } else {
        println!(
            "DUPLO remote {}. Idle. Send play to start a 15 minute session.",
            env!("CARGO_PKG_VERSION")
        );
    }
    loop {
        if !auto {
            tokio::select! {
                _ = term.recv() => return Ok(()),
                event = rx.recv() => match event {
                    None => return Ok(()),
                    Some((time, Button::Play)) if time.elapsed() < MAX_AGE => (),
                    _ => { println!("Remote idle. Ignoring input."); continue; }
                },
            }
            println!("PLAY looking for the configured bonded train");
        }
        let deadline = Instant::now() + SESSION;
        let mut wait_for_absence = false;
        'playing: loop {
            let discovery = find(options, Command::Probe, wait_for_absence);
            tokio::pin!(discovery);
            let result = loop {
                tokio::select! {
                    biased;
                    _ = term.recv() => return Ok(()),
                    _ = sleep_until(deadline), if !auto => break 'playing,
                    result = &mut discovery => break result,
                    input = rx.recv(), if auto => {
                        if input.is_none() {return Ok(())}
                        println!("Ignored input while disconnected");
                    },
                }
            };
            if let Ok(Some((session, train))) = result {
                if train.paired
                    && train.bonded
                    && train.name.as_deref().map(str::trim) == Some("DUPLO Train")
                {
                    wait_for_absence = false;
                    let mut moving = None;
                    let result = tokio::select! {
                        biased;
                        _ = term.recv() => None,
                        _ = sleep_until(deadline), if !auto => Some(Ok(Exit::End)),
                        outcome = control(&session, &train, &mut rx, &mut moving, idle_limit) => Some(outcome),
                    };
                    if let Some(ch) = moving
                        && let Err(error) = send(&session, &ch, &STOP).await
                    {
                        eprintln!("STOP failed. Check the train immediately: {error:#}");
                    }
                    release(&session, &train).await;
                    match result {
                        None => return Ok(()),
                        Some(Ok(Exit::End)) => break,
                        Some(Ok(Exit::Idle { deferred })) => wait_for_absence = deferred,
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
                        Some((_, Button::End)) if !auto => break 'playing,
                        _ => println!("Ignored input while disconnected"),
                    }
                }
            }
        }
        if auto {
            return Ok(());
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

enum Exit {
    End,
    Idle { deferred: bool },
}

struct Inactivity {
    limit: Duration,
    due: Instant,
    checking: bool,
    speed: Option<bool>,
}

impl Inactivity {
    fn new(limit: Duration) -> Self {
        Self {
            limit,
            due: Instant::now() + limit,
            checking: false,
            speed: None,
        }
    }

    fn activity(&mut self, now: Instant) {
        self.due = now + self.limit;
        self.checking = false;
    }

    fn speed(&mut self, moving: bool, now: Instant) {
        if self.speed != Some(moving) {
            println!("SPEED moving={moving}");
        }
        // Repeated zero samples must not keep an idle train awake.
        if moving || self.speed == Some(true) {
            self.activity(now);
        }
        self.speed = Some(moving);
    }
}

async fn wait_until(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn power_down(
    session: &BluetoothSession,
    ch: &CharacteristicId,
    events: &mut (impl futures_util::Stream<Item = BluetoothEvent> + Unpin),
) -> Exit {
    println!("IDLE requesting hub switch-off");
    if let Err(e) = send(session, ch, &SWITCH_OFF).await {
        eprintln!("Switch-off write failed: {e:#}");
    }
    let response = timeout(Duration::from_secs(3), async {
        while let Some(event) = events.next().await {
            match event {
                BluetoothEvent::Characteristic {
                    id,
                    event: CharacteristicEvent::Value { value },
                } if id == *ch && frames(&value).any(|frame| frame == WILL_SWITCH_OFF) => {
                    println!("IDLE hub acknowledged switch-off");
                    return true;
                }
                BluetoothEvent::Device {
                    event: DeviceEvent::Connected { connected: false },
                    ..
                } => {
                    println!("IDLE link closed after switch-off request");
                    return true;
                }
                _ => (),
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    if !response {
        eprintln!(
            "IDLE shutdown unconfirmed. Releasing link and waiting for train to disappear before reconnecting."
        );
    }
    Exit::Idle {
        deferred: !response,
    }
}

async fn control(
    session: &BluetoothSession,
    train: &DeviceInfo,
    rx: &mut Input,
    moving: &mut Option<CharacteristicId>,
    idle_limit: Option<Duration>,
) -> Result<Exit> {
    let mut events = session.device_event_stream(&train.id).await?;
    timeout(
        Duration::from_secs(40),
        exchange(session, train, false, Command::Green, idle_limit.is_some()),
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
    if idle_limit.is_some() {
        send(session, &ch, &SPEED_SUBSCRIBE).await?;
        send(session, &ch, &SPEED_REQUEST).await?;
    }
    let mut idle = idle_limit.map(Inactivity::new);
    let ready = Instant::now();
    println!("DRIVE ready. Right forward, left backward, top horn, bottom stop.");
    let mut state = Motion::Idle;
    loop {
        let idle_at = idle
            .as_ref()
            .filter(|_| matches!(state, Motion::Idle))
            .map(|i| i.due);
        // An input flood must not postpone the automatic stop.
        let key = if matches!(state, Motion::Running(_, until) if Instant::now() >= until) {
            Button::Stop
        } else {
            tokio::select! {
                biased;
                input = rx.recv() => {
                    let Some((at, mut button)) = input else { return Ok(Exit::End) };
                    if button == Button::End {return Ok(Exit::End)}
                    // Prioritize a stop behind any burst of earlier presses.
                    let pending = rx.len();
                    for _ in 0..pending {
                        if let Ok((_, later)) = rx.try_recv() {
                            if later == Button::End {return Ok(Exit::End)}
                            if later == Button::Stop {button = Button::Stop;}
                        }
                    }
                    if at < ready || (button != Button::Stop && at.elapsed() > MAX_AGE) {
                        println!("Ignored stale or pre-connection press"); continue;
                    }
                    button
                },
                _ = wait_until(state.deadline()) => match state {
                    Motion::Braking(key, _) => key,
                    _ => { println!("Automatic stop"); Button::Stop }
                },
                event = events.next() => match event {
                    None | Some(BluetoothEvent::Device {event: DeviceEvent::Connected{connected:false},..}) => bail!("Bluetooth link lost"),
                    Some(BluetoothEvent::Characteristic { id, event: CharacteristicEvent::Value{value} }) if id == ch => {
                        if let Some(clock) = &mut idle {
                            for motion in frames(&value).filter_map(speed_motion) {
                                clock.speed(motion, Instant::now());
                            }
                        }
                        continue;
                    }
                    _ => continue,
                },
                _ = wait_until(idle_at) => {
                    let clock = idle.as_mut().expect("only enabled during automatic idle");
                    if !clock.checking {
                        // Allow buttons and speed reports to cancel shutdown during this check.
                        send(session, &ch, &SPEED_REQUEST).await?;
                        clock.checking = true;
                        clock.due = Instant::now() + Duration::from_secs(2);
                    } else if clock.speed == Some(true) {
                        clock.activity(Instant::now());
                    } else {
                        if clock.speed.is_none() {
                            println!("IDLE no speed reports. Using remote inactivity.");
                        }
                        return Ok(power_down(session, &ch, &mut events).await);
                    }
                    continue;
                },
            }
        };
        if let Some(clock) = &mut idle
            && !matches!(key, Button::End | Button::Play)
        {
            clock.activity(Instant::now());
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stopped_samples_do_not_extend_idle_but_activity_cancels_the_final_check() {
        let span = Duration::from_secs(900);
        let mut clock = Inactivity::new(span);
        let initial = clock.due;
        clock.speed(false, initial - Duration::from_secs(1));
        assert_eq!(clock.due, initial);
        clock.checking = true;
        clock.speed(true, initial);
        assert!(!clock.checking);
        assert_eq!(clock.due, initial + span);
        clock.speed(false, initial + RUN);
        assert_eq!(clock.due, initial + RUN + span);
        clock.checking = true;
        clock.activity(initial + span);
        assert!(!clock.checking);
        assert_eq!(clock.due, initial + span + span);
    }
}
