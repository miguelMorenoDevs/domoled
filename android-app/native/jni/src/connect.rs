//! The Spotify Connect device: one session, registered as a TV, that plays through the AAudio sink.
//! The device advertises over zeroconf and receives its credentials from the Spotify app when the
//! device is selected. OAuth tokens are rejected by `login5`, so there is no server token here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures_util::StreamExt;
use librespot_connect::{ConnectConfig, Spirc};
use librespot_core::config::{DeviceType, SessionConfig};
use librespot_core::Session;
use librespot_discovery::Discovery;
use librespot_playback::config::PlayerConfig;
use librespot_playback::mixer::softmixer::SoftMixer;
use librespot_playback::mixer::{Mixer, MixerConfig};
use librespot_playback::player::{Player, PlayerEvent};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use crate::sink::AaudioSink;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DISCOVERY_TICK: Duration = Duration::from_secs(1);
// librespot skips an unplayable track forever; stop and say why instead.
const MAX_UNPLAYABLE: u32 = 5;
// A track that has not started this long after Loading is the audio-key failure; give up.
const MAX_LOAD: Duration = Duration::from_secs(8);
const UNPLAYABLE_REASON: &str =
    "This Spotify account cannot play on this TV. Spotify refused the audio key.";
// Stable identity: the phone remembers the device, and the discovery credentials are bound to it.
const DEVICE_ID: &str = "0123456789abcdef0123456789abcdef01234567";

/// The action codes the Kotlin `Librespot` object sends. Keep in sync with `Librespot.kt`.
pub const ACTION_PLAY: i32 = 0;
pub const ACTION_PAUSE: i32 = 1;
pub const ACTION_PLAY_PAUSE: i32 = 2;
pub const ACTION_NEXT: i32 = 3;
pub const ACTION_PREVIOUS: i32 = 4;

struct Live {
    session: Session,
    spirc: Spirc,
    task: JoinHandle<()>,
    events: JoinHandle<()>,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
static LIVE: Mutex<Option<Live>> = Mutex::new(None);
static PLAYING: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);
static UNPLAYABLE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static PLAYED: AtomicBool = AtomicBool::new(false);
static FAILURE: Mutex<Option<String>> = Mutex::new(None);

fn runtime() -> Result<&'static Runtime, String> {
    if let Some(runtime) = RUNTIME.get() {
        return Ok(runtime);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("could not start the runtime: {error}"))?;
    Ok(RUNTIME.get_or_init(|| runtime))
}

/// Advertises the device as `name`, waits for the Spotify app to select it, then registers the
/// session with the credentials that handshake returns. Blocks until the session is up or fails.
/// Replaces any session that is already running.
pub fn start(name: &str, tmp_dir: &str) -> Result<(), String> {
    android_logger::init_once(
        android_logger::Config::default()
            .with_tag("librespot")
            .with_max_level(log::LevelFilter::Trace),
    );
    stop();
    CANCEL.store(false, Ordering::SeqCst);
    UNPLAYABLE.store(0, Ordering::SeqCst);
    PLAYED.store(false, Ordering::SeqCst);
    *FAILURE
        .lock()
        .map_err(|_| "failure lock poisoned".to_owned())? = None;
    let runtime = runtime()?;

    let live = runtime.block_on(async {
        // Android uses Spotify's mobile client id; the discovery blob is bound to it.
        let client_id = SessionConfig::default().client_id;
        let discovery = Discovery::builder(DEVICE_ID.to_owned(), client_id.clone())
            .name(name.to_owned())
            .device_type(DeviceType::Tv)
            .launch()
            .map_err(|error| format!("could not advertise the device: {error}"))?;
        log::info!("advertising over zeroconf, waiting for the Spotify app to select it");
        let mut discovery = Box::pin(discovery);
        let credentials = loop {
            if CANCEL.load(Ordering::SeqCst) {
                return Err("stopped".to_owned());
            }
            match tokio::time::timeout(DISCOVERY_TICK, discovery.next()).await {
                Ok(Some(credentials)) => break credentials,
                Ok(None) => return Err("the discovery server stopped".to_owned()),
                Err(_) => continue,
            }
        };
        log::info!("received credentials from the Spotify app");

        tokio::time::timeout(CONNECT_TIMEOUT, async {
            let session = Session::new(
                SessionConfig {
                    client_id,
                    device_id: DEVICE_ID.to_owned(),
                    // Android's default temp dir is /data/local/tmp, which the app cannot write.
                    tmp_dir: std::path::PathBuf::from(tmp_dir),
                    ..SessionConfig::default()
                },
                None,
            );

            let mixer: std::sync::Arc<dyn Mixer> = std::sync::Arc::new(
                SoftMixer::open(MixerConfig::default())
                    .map_err(|error| format!("could not open the mixer: {error}"))?,
            );
            let player = Player::new(
                PlayerConfig::default(),
                session.clone(),
                mixer.get_soft_volume(),
                || Box::new(AaudioSink::open()),
            );
            let mut player_events = player.get_player_event_channel();
            let events = tokio::spawn(async move {
                let mut loading_since: Option<std::time::Instant> = None;
                loop {
                    match tokio::time::timeout(Duration::from_secs(1), player_events.recv()).await {
                        Ok(Some(event)) => match event {
                            PlayerEvent::Playing { .. } => {
                                loading_since = None;
                                PLAYING.store(true, Ordering::SeqCst);
                                PLAYED.store(true, Ordering::SeqCst);
                                UNPLAYABLE.store(0, Ordering::SeqCst);
                            }
                            PlayerEvent::Loading { .. } => {
                                loading_since = Some(std::time::Instant::now());
                                PLAYING.store(false, Ordering::SeqCst);
                                PLAYED.store(false, Ordering::SeqCst);
                            }
                            // A track that ends without ever playing was unplayable (the key
                            // was refused), not a normal end; stop instead of skipping forever.
                            PlayerEvent::Unavailable { .. }
                            | PlayerEvent::Stopped { .. }
                            | PlayerEvent::EndOfTrack { .. } => {
                                loading_since = None;
                                PLAYING.store(false, Ordering::SeqCst);
                                if PLAYED.swap(false, Ordering::SeqCst) {
                                    UNPLAYABLE.store(0, Ordering::SeqCst);
                                } else {
                                    let count = UNPLAYABLE.fetch_add(1, Ordering::SeqCst) + 1;
                                    if count >= MAX_UNPLAYABLE {
                                        if let Ok(mut failure) = FAILURE.lock() {
                                            if failure.is_none() {
                                                *failure = Some(UNPLAYABLE_REASON.to_owned());
                                            }
                                        }
                                    }
                                }
                            }
                            PlayerEvent::Paused { .. } => PLAYING.store(false, Ordering::SeqCst),
                            _ => {}
                        },
                        Ok(None) => break,
                        Err(_) => {
                            if loading_since
                                .is_some_and(|since| since.elapsed() >= MAX_LOAD)
                            {
                                loading_since = None;
                                if let Ok(mut failure) = FAILURE.lock() {
                                    if failure.is_none() {
                                        log::warn!("stopping: {UNPLAYABLE_REASON}");
                                        *failure = Some(UNPLAYABLE_REASON.to_owned());
                                    }
                                }
                            }
                        }
                    }
                }
            });

            let config = ConnectConfig {
                name: name.to_owned(),
                device_type: DeviceType::Tv,
                ..ConnectConfig::default()
            };
            let (spirc, task) = Spirc::new(config, session.clone(), credentials, player, mixer)
                .await
                .map_err(|error| format!("could not register the device: {error}"))?;

            Ok::<Live, String>(Live {
                session,
                spirc,
                task: tokio::spawn(task),
                events,
            })
        })
        .await
        .map_err(|_| "Spotify did not answer in time".to_owned())?
    })?;

    if CANCEL.load(Ordering::SeqCst) {
        let _ = live.spirc.shutdown();
        live.session.shutdown();
        live.task.abort();
        live.events.abort();
        return Err("stopped".to_owned());
    }
    *LIVE
        .lock()
        .map_err(|_| "session lock poisoned".to_owned())? = Some(live);
    Ok(())
}

/// Shuts the running session down, if any. The device disappears from the phone's list.
pub fn stop() {
    CANCEL.store(true, Ordering::SeqCst);
    let Ok(mut guard) = LIVE.lock() else { return };
    if let Some(live) = guard.take() {
        let _ = live.spirc.shutdown();
        live.session.shutdown();
        live.task.abort();
        live.events.abort();
    }
    PLAYING.store(false, Ordering::SeqCst);
    UNPLAYABLE.store(0, Ordering::SeqCst);
    PLAYED.store(false, Ordering::SeqCst);
    if let Ok(mut failure) = FAILURE.lock() {
        *failure = None;
    }
}

/// The reason playback stopped, if it did. Cleared by `start` and `stop`.
pub fn failure() -> Option<String> {
    FAILURE.lock().ok().and_then(|failure| failure.clone())
}

/// Plays, pauses, skips. A no-op when no session is running.
pub fn control(action: i32) {
    let Ok(guard) = LIVE.lock() else { return };
    let Some(live) = guard.as_ref() else { return };
    match action {
        ACTION_PLAY => {
            let _ = live.spirc.play();
        }
        ACTION_PAUSE => {
            let _ = live.spirc.pause();
        }
        ACTION_PLAY_PAUSE => {
            let _ = live.spirc.play_pause();
        }
        ACTION_NEXT => {
            let _ = live.spirc.next();
        }
        ACTION_PREVIOUS => {
            let _ = live.spirc.prev();
        }
        _ => {}
    }
}

/// True while the player reports a track playing.
pub fn is_playing() -> bool {
    PLAYING.load(Ordering::SeqCst)
}

/// False once the session has dropped its connection or the Connect task has ended.
pub fn is_alive() -> bool {
    if failure().is_some() {
        return false;
    }
    let Ok(guard) = LIVE.lock() else { return false };
    guard
        .as_ref()
        .is_some_and(|live| !live.session.is_invalid() && !live.task.is_finished())
}
