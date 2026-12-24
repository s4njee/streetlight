mod input;
mod media;

use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, ensure};
use jni::{
    JNIEnv,
    objects::{JByteArray, JByteBuffer, JFloatArray, JObject, JString},
    sys::{jboolean, jbyteArray, jint, jlong, jstring},
};
use serde_json::{Value, json};
use streetlight_client_core::touch::TouchPad;
use streetlight_client_core::{
    ChatAction, ChatReply, Client, ClientCaps, ClipboardAction, ClipboardContent, ConnectOptions, FileJob, DisplayTarget, InputEvent, KeyframeRequester, MediaSink,
    StreamInfo, StreamRequest, VideoFrame,
};

use input::Held;
use media::{AudioDecoder, HEADER_BYTES, Media, STALE};

const ABI_VERSION: jint = 9;
static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);
static NEXT_GENERATION: AtomicI64 = AtomicI64::new(1);
static SESSIONS: LazyLock<Mutex<HashMap<i64, Arc<Session>>>> = LazyLock::new(Mutex::default);
/// File transfers, which outlive the session they started on (DESK-4).
static JOBS: LazyLock<Mutex<HashMap<i64, Arc<AndroidJob>>>> = LazyLock::new(Mutex::default);

/// A file job and what the app polls of it: its stage and bytes, and a flag that stops it.
struct AndroidJob {
    job: FileJob,
    stage: AtomicU8,
    done: AtomicU64,
    stop: AtomicBool,
}

fn job(id: jlong) -> Result<Arc<AndroidJob>> {
    JOBS.lock().unwrap().get(&id).cloned().context("file transfer ended")
}

fn add_job(job: FileJob) -> jlong {
    let id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    let job = AndroidJob { job, stage: AtomicU8::new(0), done: AtomicU64::new(0), stop: AtomicBool::new(false) };
    JOBS.lock().unwrap().insert(id, Arc::new(job));
    id
}

#[derive(Default)]
struct Session {
    /// Connect, pair, start and graceful stop must run in order. Terminal close
    /// deliberately does not take this lock, so it can cancel a waiting pair.
    operations: Mutex<()>,
    state: Mutex<State>,
    media: Arc<Media>,
    audio: Mutex<AudioDecoder>,
}

#[derive(Default)]
struct State {
    closed: bool,
    peer: Option<Arc<Client>>,
    generation: i64,
    session_epoch: u64,
    running: bool,
    local_control: bool,
    touch_supported: bool,
    held: Held,
}

impl Session {
    fn peer(&self) -> Result<Arc<Client>> {
        let state = self.state.lock().unwrap();
        ensure!(!state.closed, "session closed");
        state.peer.clone().context("not connected")
    }

    fn connect(&self, options: ConnectOptions, pin: Option<&str>) -> Result<Value> {
        let _op = self.operations.lock().unwrap();
        {
            let state = self.state.lock().unwrap();
            ensure!(
                !state.closed && state.peer.is_none(),
                "session is closed or already connected"
            );
        }
        let (client, welcome) = Client::connect_pinned(options, pin)?;
        client.set_local_input_enabled(false);
        let mut state = self.state.lock().unwrap();
        ensure!(!state.closed, "connection cancelled");
        state.touch_supported = welcome.capabilities.as_ref().is_some_and(|caps| caps.touch);
        state.peer = Some(Arc::new(client));
        Ok(json!({
            "host_name": welcome.host_name, "paired": welcome.paired,
            "host_fingerprint": welcome.host_fingerprint, "capabilities": welcome.capabilities
        }))
    }

    fn pair(&self, pin: &str) -> Result<bool> {
        ensure!(
            pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit()),
            "PIN must contain four digits"
        );
        let _op = self.operations.lock().unwrap();
        self.peer()?.pair(pin)
    }

    fn start(&self, request: StreamRequest, target: Option<DisplayTarget>) -> Result<Value> {
        self.begin(|client, sink| client.start_display(request, target, sink))
    }

    /// Asks the viewer in control to let this one watch (DESK-6); blocks until it answers.
    fn watch(&self, request: StreamRequest, full_chroma: bool) -> Result<Value> {
        self.begin(|client, sink| client.watch(request, full_chroma, sink))
    }

    /// The room, and the stream's size now: a watched stream can go on at another size, under a
    /// new epoch, without a call.
    fn viewers(&self, generation: i64) -> Result<Value> {
        let mut state = self.state.lock().unwrap();
        ensure!(!state.closed, "session closed");
        let client = state.peer.clone().context("not connected")?;
        if state.running && state.generation == generation && client.session_epoch() != 0 {
            state.session_epoch = client.session_epoch();
        }
        let (width, height) = client.stream_size();
        Ok(json!({ "room": client.room_json(), "width": width, "height": height, "permissions": client.permissions() }))
    }

    fn room<T>(&self, act: impl FnOnce(&Client) -> Result<T>) -> Result<Value> {
        let client = self.peer()?;
        act(&client)?;
        client.room_json().context("the host didn't say who is in the stream")
    }

    /// Input with no picture (DESK-14), under a generation like a stream's
    fn trackpad(&self) -> Result<Value> {
        let _op = self.operations.lock().unwrap();
        let (generation, client) = {
            let mut state = self.state.lock().unwrap();
            ensure!(!state.closed, "session closed");
            ensure!(state.generation == 0, "stop the current stream before starting another");
            state.generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            (state.generation, state.peer.clone().context("not connected")?)
        };
        let started = client.start_input_only();
        let mut state = self.state.lock().unwrap();
        ensure!(!state.closed && state.generation == generation, "start cancelled");
        match started {
            Ok(epoch) => {
                (state.running, state.session_epoch) = (true, epoch);
                Ok(json!({ "generation": generation, "text": client.supports_text() }))
            }
            Err(error) => {
                state.generation = 0;
                Err(error)
            }
        }
    }

    fn begin(&self, run: impl FnOnce(&Client, AndroidSink) -> Result<StreamInfo>) -> Result<Value> {
        let _op = self.operations.lock().unwrap();
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let client = {
            let mut state = self.state.lock().unwrap();
            ensure!(!state.closed, "session closed");
            ensure!(
                state.generation == 0,
                "stop the current stream before starting another"
            );
            let client = state.peer.clone().context("not connected")?;
            client.set_local_input_enabled(false);
            self.media.reset(generation);
            state.generation = generation;
            client
        };
        let sink = AndroidSink {
            queue: self.media.clone(),
            keyframes: client.keyframe_requester(),
            generation,
        };
        let result = run(&client, sink);
        let mut state = self.state.lock().unwrap();
        ensure!(
            !state.closed && state.generation == generation,
            "start cancelled"
        );
        match result {
            Ok(info) => {
                state.running = true;
                self.audio.lock().unwrap().prepare(generation, info.audio_channels);
                state.session_epoch = u64::from_le_bytes(info.token[..8].try_into().unwrap());
                Ok(stream_json(generation, &info, &client))
            }
            Err(error) => {
                state.generation = 0;
                self.media.reset(0);
                Err(error)
            }
        }
    }

    /// Gives stream `generation`'s own monitor a new size (DESK-2). The same generation goes on;
    /// its frames come at the new size from the next keyframe, and chat follows its new epoch.
    fn resize(&self, generation: i64, width: u32, height: u32) -> Result<Value> {
        let _op = self.operations.lock().unwrap();
        let client = {
            let state = self.state.lock().unwrap();
            ensure!(!state.closed && state.running && state.generation == generation, "desktop session changed");
            state.peer.clone().context("not connected")?
        };
        let info = client.resize_display(width, height)?;
        let mut state = self.state.lock().unwrap();
        ensure!(!state.closed && state.running && state.generation == generation, "desktop session changed");
        state.session_epoch = u64::from_le_bytes(info.token[..8].try_into().unwrap());
        Ok(stream_json(generation, &info, &client))
    }

    fn stop(&self, generation: i64) {
        let _op = self.operations.lock().unwrap();
        let client = {
            let mut state = self.state.lock().unwrap();
            if state.closed || generation == 0 || generation != state.generation {
                return;
            }
            self.invalidate(&mut state);
            state.peer.clone()
        };
        if let Some(client) = client {
            client.stop();
        }
    }

    fn disable_input(state: &mut State) {
        if let Some(client) = &state.peer {
            state.held.release(|event| client.send_input(event));
            client.set_local_input_enabled(false);
        } else {
            state.held.release(|_| {});
        }
        state.local_control = false;
    }

    fn invalidate(&self, state: &mut State) {
        Self::disable_input(state);
        state.running = false;
        state.generation = 0;
        state.session_epoch = 0;
        self.media.reset(0);
    }

    fn close(&self) {
        let client = {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return;
            }
            state.closed = true;
            self.invalidate(&mut state);
            state.peer.take()
        };
        // A pending operation can own a clone, so explicitly interrupt it.
        if let Some(client) = client {
            client.disconnect();
        }
    }

    fn grants_control(state: &State, generation: i64, client: &Client) -> bool {
        state.running
            && generation != 0
            && state.generation == generation
            && (client.permissions().is_some_and(|p| p.control) || client.players().is_some_and(|p| p.you))
    }

    fn allow_input(&self, generation: i64, enabled: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(client) = state.peer.clone() else {
            return false;
        };
        if generation == 0 || generation != state.generation {
            return false;
        }
        if enabled && Self::grants_control(&state, generation, &client) {
            state.local_control = true;
            client.set_local_input_enabled(true);
            true
        } else {
            Self::disable_input(&mut state);
            !enabled
        }
    }

    fn input(&self, generation: i64, event: InputEvent) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(client) = state.peer.clone() else {
            return false;
        };
        if !state.local_control
            || !Self::grants_control(&state, generation, &client)
            || (matches!(event, InputEvent::Touch { .. }) && !state.touch_supported)
            || (matches!(event, InputEvent::Pen(_)) && !client.supports_pen())
            || (matches!(event, InputEvent::Text(_)) && !client.supports_text())
            || !state.held.accept(&event)
        {
            return false;
        }
        client.send_input(event);
        true
    }

    /// What the host sends for the controllers of the stream `generation`: whether it can present
    /// a DualSense, and the rumble and light bars to play since the last call.
    fn pad_feedback(&self, generation: i64) -> Value {
        let state = self.state.lock().unwrap();
        let Some(client) = state.peer.clone().filter(|_| state.running && state.generation == generation) else {
            return json!({ "dualsense": false, "rumble": [], "lights": [] });
        };
        drop(state);
        let rumble: Vec<Value> = client.take_gamepad_rumble().iter()
            .map(|r| json!({ "id": r.id, "low": r.low, "high": r.high, "duration_ms": r.duration_ms })).collect();
        let lights: Vec<Value> = client.take_gamepad_lights().iter()
            .map(|l| json!({ "id": l.id, "rgb": l.rgb, "player": l.player })).collect();
        json!({ "dualsense": client.presents_dualsense(), "rumble": rumble, "lights": lights })
    }

    fn refresh(&self, generation: i64) -> bool {
        let state = self.state.lock().unwrap();
        if !state.running || state.generation != generation || !self.media.clear_video(generation) {
            return false;
        }
        if let Some(client) = &state.peer {
            client.request_idr();
        }
        true
    }

    fn stats(&self) -> Result<Value> {
        let peer = self.peer()?;
        Ok(
            json!({ "stats": peer.stats(), "stop_reason": peer.stopped_reason(), "reconnectable": peer.reconnectable(),
                "lock": peer.pc_lock().message() }),
        )
    }

    fn clipboard(&self, generation: i64, action: ClipboardAction) -> Result<Option<String>> {
        let (peer, epoch) = self.live_peer(generation)?;
        let reply = peer.clipboard_at(epoch, action)?;
        self.live_peer(generation)?;
        Ok(reply)
    }

    fn clipboard_read_rich(&self, generation: i64) -> Result<Option<ClipboardContent>> {
        let (peer, epoch) = self.live_peer(generation)?;
        let content = peer.clipboard_read_rich(epoch)?;
        self.live_peer(generation)?;
        Ok(content)
    }

    fn clipboard_write_rich(&self, generation: i64, content: ClipboardContent) -> Result<()> {
        let (peer, epoch) = self.live_peer(generation)?;
        peer.clipboard_write_rich(epoch, content)?;
        self.live_peer(generation)?;
        Ok(())
    }

    /// The host's offered file as JSON.
    fn offered_file(&self, generation: i64) -> Result<Option<String>> {
        let (peer, epoch) = self.live_peer(generation)?;
        peer.offered_file_at(epoch)?.map(|offer| serde_json::to_string(&offer).map_err(Into::into)).transpose()
    }

    /// Runs or resumes a file job on this stream: whether it finished, or the connection dropped.
    fn run_file_job(&self, generation: i64, job: &AndroidJob) -> Result<bool> {
        let (peer, epoch) = self.live_peer(generation)?;
        let result = job.job.run(&peer, epoch, &|stage, done, _| {
            job.stage.store(stage, Ordering::Relaxed);
            job.done.store(done, Ordering::Relaxed);
            !job.stop.load(Ordering::Relaxed)
        });
        match result {
            Ok(()) => Ok(true),
            Err(error) if streetlight_client_core::file_interrupted(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn chat(&self, generation: i64, action: ChatAction) -> Result<ChatReply> {
        let (peer, epoch) = self.live_peer(generation)?;
        let reply = peer.chat_at(epoch, action)?;
        self.live_peer(generation)?;
        Ok(reply)
    }

    fn live_peer(&self, generation: i64) -> Result<(Arc<Client>, u64)> {
        let state = self.state.lock().unwrap();
        ensure!(!state.closed && state.running && state.generation == generation, "desktop session changed");
        Ok((state.peer.clone().context("not connected")?, state.session_epoch))
    }
}

/// A stream as Kotlin sees it. Session keys and the media probe token stay inside Rust.
fn stream_json(generation: i64, info: &StreamInfo, client: &Client) -> Value {
    json!({ "generation": generation, "codec": info.codec, "color": info.color,
        "width": info.width, "height": info.height, "fps": info.fps,
        "cursor_metadata": info.cursor_metadata, "audio_channels": info.audio_channels,
        "audio_sample_rate": info.audio_sample_rate, "permissions": client.permissions() })
}

struct AndroidSink {
    queue: Arc<Media>,
    keyframes: KeyframeRequester,
    generation: i64,
}

impl MediaSink for AndroidSink {
    fn video(&mut self, frame: VideoFrame) {
        if self.queue.push_video(self.generation, frame) {
            self.keyframes.request();
        }
    }
    fn audio(&mut self, packet: &[u8]) {
        self.queue.push_audio(self.generation, Some(packet));
    }
    fn audio_lost(&mut self) {
        self.queue.push_audio(self.generation, None);
    }
}

fn lookup(handle: jlong) -> Result<Arc<Session>> {
    SESSIONS
        .lock()
        .unwrap()
        .get(&handle)
        .cloned()
        .context("session closed")
}

fn call<T>(mut env: JNIEnv<'_>, fallback: T, body: impl FnOnce(&mut JNIEnv<'_>) -> Result<T>) -> T {
    let reason = match catch_unwind(AssertUnwindSafe(|| body(&mut env))) {
        Ok(Ok(value)) => return value,
        Ok(Err(error)) => format!("{error:#}"),
        Err(_) => "Streetlight native bridge failed".into(),
    };
    if !env.exception_check().unwrap_or(true) {
        let _ = env.throw_new("java/lang/IllegalStateException", reason);
    }
    fallback
}

fn string(env: &mut JNIEnv<'_>, value: &JString<'_>) -> Result<String> {
    Ok(env.get_string(value)?.into())
}

fn output(env: &mut JNIEnv<'_>, value: Value) -> Result<jstring> {
    Ok(env.new_string(serde_json::to_string(&value)?)?.into_raw())
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_abiVersion(
    _: JNIEnv,
    _: JObject,
) -> jint {
    ABI_VERSION
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_create(
    env: JNIEnv,
    _: JObject,
) -> jlong {
    call(env, 0, |_| {
        let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        SESSIONS
            .lock()
            .unwrap()
            .insert(handle, Arc::new(Session::default()));
        Ok(handle)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_connect(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    host: JString,
    name: JString,
    directory: JString,
    caps: JString,
    expected: JString,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let expected = if expected.is_null() {
            None
        } else {
            Some(string(env, &expected)?)
        };
        let caps: ClientCaps =
            serde_json::from_str(&string(env, &caps)?).context("invalid client capabilities")?;
        let options = ConnectOptions {
            host: string(env, &host)?,
            client_name: string(env, &name)?,
            data_dir: PathBuf::from(string(env, &directory)?),
            caps,
        };
        output(env, lookup(handle)?.connect(options, expected.as_deref())?)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_randomPin(
    env: JNIEnv,
    _: JObject,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        Ok(env
            .new_string(streetlight_client_core::random_pin())?
            .into_raw())
    })
}

/// What to type so that the text `old`, typed just before, becomes `new` (DESK-11)
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_retype(
    env: JNIEnv,
    _: JObject,
    old: JString,
    new: JString,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let typed = streetlight_client_core::retype(&string(env, &old)?, &string(env, &new)?);
        Ok(env.new_string(typed)?.into_raw())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_pair(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    pin: JString,
) -> jboolean {
    call(env, 0, |env| {
        Ok(lookup(handle)?.pair(&string(env, &pin)?)?.into())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_start(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    request: JString,
    target: JString,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let request =
            serde_json::from_str(&string(env, &request)?).context("invalid stream request")?;
        let target = if target.is_null() {
            None
        } else {
            Some(serde_json::from_str(&string(env, &target)?).context("invalid display target")?)
        };
        output(env, lookup(handle)?.start(request, target)?)
    })
}

/// The privacy screen for the next streams (DESK-8): 0 off, 1 blank the host's monitors, 2 block
/// its keyboard and mouse too.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_privacyScreen(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    mode: jint,
) {
    call(env, (), |_| {
        lookup(handle)?.peer()?.set_privacy_screen(streetlight_client_core::privacy_mode(mode.clamp(0, 2) as u8));
        Ok(())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_resize(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    width: jint,
    height: jint,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let size = |n: jint| u32::try_from(n).context("invalid size");
        output(env, lookup(handle)?.resize(generation, size(width)?, size(height)?)?)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_watch(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    request: JString,
    full_chroma: jboolean,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let request = serde_json::from_str(&string(env, &request)?).context("invalid stream request")?;
        output(env, lookup(handle)?.watch(request, full_chroma != 0)?)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_viewers(env: JNIEnv, _: JObject, handle: jlong, generation: jlong) -> jstring {
    call(env, std::ptr::null_mut(), |env| { let value = lookup(handle)?.viewers(generation)?; output(env, value) })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_followViewers(env: JNIEnv, _: JObject, handle: jlong) -> jstring {
    call(env, std::ptr::null_mut(), |env| { let value = lookup(handle)?.room(Client::follow_viewers)?; output(env, value) })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_askControl(env: JNIEnv, _: JObject, handle: jlong) -> jstring {
    call(env, std::ptr::null_mut(), |env| { let value = lookup(handle)?.room(Client::ask_control)?; output(env, value) })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_answerViewer(
    env: JNIEnv, _: JObject, handle: jlong, id: jlong, allow: jboolean,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let value = lookup(handle)?.room(|client| client.answer_viewer(id as u64, allow != 0))?;
        output(env, value)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_giveControl(env: JNIEnv, _: JObject, handle: jlong, id: jlong) -> jstring {
    call(env, std::ptr::null_mut(), |env| { let value = lookup(handle)?.room(|client| client.give_control(id as u64))?; output(env, value) })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_askToPlay(env: JNIEnv, _: JObject, handle: jlong) -> jstring {
    call(env, std::ptr::null_mut(), |env| { let value = lookup(handle)?.room(Client::ask_to_play)?; output(env, value) })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_letPlay(
    env: JNIEnv, _: JObject, handle: jlong, id: jlong, play: jboolean,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| { let value = lookup(handle)?.room(|client| client.let_play(id as u64, play != 0))?; output(env, value) })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_supportsMicrophone(env: JNIEnv, _: JObject, handle: jlong) -> jboolean {
    call(env, 0, |_| Ok(u8::from(lookup(handle)?.peer()?.supports_microphone())))
}

/// This device's microphone on the PC, on or off (GAME-10). Throws when the host refuses.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_setMicrophone(env: JNIEnv, _: JObject, handle: jlong, on: jboolean) -> jboolean {
    call(env, 0, |_| { lookup(handle)?.peer()?.set_microphone(on != 0)?; Ok(1) })
}

/// Sends `count` mono 48 kHz samples. False once the host no longer takes them.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_pushMicrophone(env: JNIEnv, _: JObject, handle: jlong, pcm: JFloatArray, count: jint) -> jboolean {
    call(env, 0, |env| {
        let peer = lookup(handle)?.peer()?;
        let mut samples = vec![0f32; usize::try_from(count)?.min(48_000)];
        env.get_float_array_region(&pcm, 0, &mut samples)?;
        peer.push_microphone(&samples);
        Ok(u8::from(peer.microphone()))
    })
}

/// Saves the stream into `path` from its next keyframe (DESK-15).
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_recordStart(env: JNIEnv, _: JObject, handle: jlong, path: JString) -> jboolean {
    call(env, 0, |env| {
        let path = string(env, &path)?;
        lookup(handle)?.peer()?.start_recording(path.into())?;
        Ok(1)
    })
}

/// Finishes the recording: its status as JSON, or null when there was none.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_recordStop(env: JNIEnv, _: JObject, handle: jlong) -> jstring {
    call(env, std::ptr::null_mut(), |env| Ok(match lookup(handle)?.peer()?.stop_recording() {
        Some(done) => env.new_string(serde_json::to_string(&done)?)?.into_raw(),
        None => std::ptr::null_mut(),
    }))
}

/// The recording as it goes, or null when there is none.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_recordStatus(env: JNIEnv, _: JObject, handle: jlong) -> jstring {
    call(env, std::ptr::null_mut(), |env| Ok(match lookup(handle)?.peer()?.recording() {
        Some(now) => env.new_string(serde_json::to_string(&now)?)?.into_raw(),
        None => std::ptr::null_mut(),
    }))
}

/// Whether the host shows that this device records.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_recordingNotice(env: JNIEnv, _: JObject, handle: jlong) -> jboolean {
    call(env, 0, |_| Ok(u8::from(lookup(handle)?.peer()?.supports_recording_notice())))
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_trackpad(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| output(env, lookup(handle)?.trackpad()?))
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_displays(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        output(
            env,
            serde_json::to_value(lookup(handle)?.peer()?.displays()?)?,
        )
    })
}

/// The host's app list: the desktop, plus the apps this device may start.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_apps(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        output(env, serde_json::to_value(lookup(handle)?.peer()?.apps()?)?)
    })
}

/// The host's running game as JSON (`null` for none). A non-null `quit` quits that app first.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_appSession(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    quit: JString,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let peer = lookup(handle)?.peer()?;
        let session = if quit.is_null() { peer.app_session()? } else { peer.quit_app(&string(env, &quit)?)? };
        output(env, serde_json::to_value(session)?)
    })
}

/// The host's pointer now (GAME-7), as `sl_pointer` in the C interface: x, y, the picture's width
/// and height, the image's id or 0, and whether it's visible and whether a game took the mouse.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_pointer(env: JNIEnv, _: JObject, handle: jlong, out: jni::objects::JIntArray) -> jboolean {
    call(env, 0, |env| {
        let client = lookup(handle)?.peer()?;
        let cursor = client.cursor();
        let p = cursor.position;
        let shape = cursor.bitmap.as_ref().filter(|b| b.id == p.shape_id).map_or(0, |b| b.id);
        env.set_int_array_region(&out, 0, &[p.x, p.y, p.source_width as i32, p.source_height as i32, shape as i32,
            (p.visible && shape != 0).into(), client.pointer_captured().into()])?;
        Ok(1)
    })
}

/// The pointer image `shape`: width, height and hotspot as four little-endian numbers, then
/// premultiplied RGBA. Null when the host's image is another one now.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_pointerImage(env: JNIEnv, _: JObject, handle: jlong, shape: jint) -> jni::sys::jbyteArray {
    call(env, std::ptr::null_mut(), |env| {
        let Some(image) = lookup(handle)?.peer()?.cursor().bitmap.filter(|b| b.id == shape as u32 && b.valid())
            else { return Ok(std::ptr::null_mut()) };
        let mut bytes = Vec::with_capacity(16 + image.rgba.len());
        for n in [image.width as i32, image.height as i32, image.hotspot_x, image.hotspot_y] { bytes.extend(n.to_le_bytes()); }
        bytes.extend_from_slice(&image.rgba);
        Ok(env.byte_array_from_slice(&bytes)?.into_raw())
    })
}

/// Where a game has its on-screen controls (GAME-6); `layout` replaces it first.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_touchLayout(env: JNIEnv, _: JObject, handle: jlong, app: JString, layout: JString) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let peer = lookup(handle)?.peer()?;
        let app = string(env, &app)?;
        if !layout.is_null() { peer.set_touch_layout(&app, serde_json::from_str(&string(env, &layout)?)?)?; }
        output(env, serde_json::to_value(peer.touch_layout(&app))?)
    })
}

/// An on-screen controller. The view that made it uses it on its own thread, and frees it.
fn touch_pad<'a>(pad: jlong) -> Result<&'a mut TouchPad> {
    anyhow::ensure!(pad != 0, "the on-screen controller is gone");
    // SAFETY: a non-zero value is what `touchNew` gave the one view that uses it, on one thread.
    Ok(unsafe { &mut *(pad as *mut TouchPad) })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_touchNew(env: JNIEnv, _: JObject, layout: JString) -> jlong {
    call(env, 0, |env| Ok(Box::into_raw(Box::new(TouchPad::new(serde_json::from_str(&string(env, &layout)?)?))) as jlong))
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_touchFree(env: JNIEnv, _: JObject, pad: jlong) {
    // SAFETY: as in `touch_pad`, and the view doesn't use it again.
    call(env, (), |_| { drop(unsafe { Box::from_raw(touch_pad(pad)?) }); Ok(()) })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_touchResize(env: JNIEnv, _: JObject, pad: jlong, width: f32, height: f32) {
    call(env, (), |_| { touch_pad(pad)?.resize(width, height); Ok(()) })
}

/// Phase 0 is down, 1 a move and 2 up. False for a finger that came down on no control.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_touchFinger(env: JNIEnv, _: JObject, pad: jlong, finger: jlong, phase: jint, x: f32, y: f32) -> jboolean {
    call(env, 0, |_| {
        let pad = touch_pad(pad)?;
        match phase { 0 => return Ok(pad.down(finger as u64, x, y).into()), 1 => pad.moved(finger as u64, x, y), _ => pad.up(finger as u64) }
        Ok(1)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_touchTurned(env: JNIEnv, _: JObject, pad: jlong, x: f32, y: f32, z: f32, turns: jint) {
    call(env, (), |_| { touch_pad(pad)?.turned([x, y, z], turns.rem_euclid(4) as u8); Ok(()) })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_touchClear(env: JNIEnv, _: JObject, pad: jlong) {
    call(env, (), |_| { touch_pad(pad)?.clear(); Ok(()) })
}

/// Where to draw the layout's `index`th control: x, y and radius
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_touchSpot(env: JNIEnv, _: JObject, pad: jlong, index: jint) -> jni::sys::jfloatArray {
    call(env, std::ptr::null_mut(), |env| {
        let Some((x, y, radius)) = touch_pad(pad)?.drawn(index as usize) else { return Ok(std::ptr::null_mut()) };
        let out = env.new_float_array(3)?;
        env.set_float_array_region(&out, 0, &[x, y, radius])?;
        Ok(out.into_raw())
    })
}

/// Buttons, left stick, right stick and triggers
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_touchState(env: JNIEnv, _: JObject, pad: jlong) -> jni::sys::jintArray {
    call(env, std::ptr::null_mut(), |env| {
        let s = touch_pad(pad)?.state(0);
        let out = env.new_int_array(7)?;
        env.set_int_array_region(&out, 0, &[s.buttons as i32, s.lx.into(), s.ly.into(), s.rx.into(), s.ry.into(), s.lt.into(), s.rt.into()])?;
        Ok(out.into_raw())
    })
}

/// Sends the on-screen controller as it is now, as controller `id`.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_touchInput(env: JNIEnv, _: JObject, handle: jlong, generation: jlong, pad: jlong, id: jint) -> jboolean {
    call(env, 0, |_| {
        let viewer = lookup(handle)?;
        let event = viewer.peer()?.touch_event(touch_pad(pad)?.state(id as u8));
        Ok(viewer.input(generation, event).into())
    })
}

/// Frames as evenly as they were captured, rather than as soon as they can show (GAME-8)
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_smooth(env: JNIEnv, _: JObject, handle: jlong, smooth: jboolean) {
    call(env, (), |_| {
        lookup(handle)?.peer()?.set_pacing(if smooth != 0 { streetlight_client_core::Pacing::Smooth } else { streetlight_client_core::Pacing::Latency });
        Ok(())
    })
}

/// This device's settings for a game (GAME-12); `settings` replaces them first, when given.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_gameSettings(env: JNIEnv, _: JObject, handle: jlong, app: JString, settings: JString) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let peer = lookup(handle)?.peer()?;
        let app = string(env, &app)?;
        if !settings.is_null() { peer.set_game_profile(&app, serde_json::from_str(&string(env, &settings)?)?)?; }
        output(env, serde_json::to_value(peer.game_profile(&app))?)
    })
}

/// An app's JPEG or PNG from the host, or null when it has none.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_artwork(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    id: JString,
) -> jbyteArray {
    call(env, std::ptr::null_mut(), |env| {
        let id = string(env, &id)?;
        Ok(match lookup(handle)?.peer()?.app_artwork(&id)? {
            Some(image) => env.byte_array_from_slice(&image)?.into_raw(),
            None => std::ptr::null_mut(),
        })
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_reportPlayback(env: JNIEnv, _: JObject, handle: jlong, decoded: jlong, errors: jlong) {
    call(env, (), |_| {
        lookup(handle)?.peer()?.report_playback(decoded.max(0) as u64, errors.max(0) as u64);
        Ok(())
    })
}

/// Pairs by a host's link (TRUST-2): {address, fingerprint} to connect with.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_acceptInvitation(env: JNIEnv, _: JObject, link: JString, name: JString, directory: JString) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let (address, fingerprint) = Client::accept_invitation(&string(env, &link)?, &string(env, &name)?, PathBuf::from(string(env, &directory)?))?;
        output(env, json!({ "address": address, "fingerprint": fingerprint }))
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_support(env: JNIEnv, _: JObject) -> jstring {
    call(env, std::ptr::null_mut(), |env| output(env, streetlight_client_core::support::report()))
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_stats(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        output(env, lookup(handle)?.stats()?)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_poll(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    out: JByteBuffer,
    audio: jboolean,
) -> jint {
    call(env, STALE, |env| {
        let Some(session) = SESSIONS.lock().unwrap().get(&handle).cloned() else {
            return Ok(STALE);
        };
        let capacity = env.get_direct_buffer_capacity(&out)?;
        ensure!(
            (HEADER_BYTES..=8 * 1024 * 1024 + HEADER_BYTES).contains(&capacity),
            "invalid polling buffer size"
        );
        let data = env.get_direct_buffer_address(&out)?;
        // The PollReader owns this direct buffer exclusively and uses it on one
        // worker at a time. JNI keeps the local reference alive until we return.
        let bytes = unsafe { std::slice::from_raw_parts_mut(data, capacity) };
        Ok(session.media.poll(generation, bytes, audio != 0))
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_pollPcm(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    out: JByteBuffer,
) -> jint {
    call(env, STALE, |env| {
        let Some(session) = SESSIONS.lock().unwrap().get(&handle).cloned() else {
            return Ok(STALE);
        };
        let size = env.get_direct_buffer_capacity(&out)?;
        ensure!(
            (media::PCM_BUFFER_BYTES..=8192).contains(&size),
            "invalid PCM polling buffer size"
        );
        let data = env.get_direct_buffer_address(&out)?;
        // Same single-owner direct buffer contract as the encoded poll method.
        let output = unsafe { std::slice::from_raw_parts_mut(data, size) };
        let result = session
            .audio
            .lock()
            .unwrap()
            .poll(&session.media, generation, output);
        result
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_inputEnabled(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    enabled: jboolean,
) -> jboolean {
    call(env, 0, |_| {
        Ok(lookup(handle)?.allow_input(generation, enabled != 0).into())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_input(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    event: JString,
) -> jboolean {
    call(env, 0, |env| {
        let event = serde_json::from_str(&string(env, &event)?).context("invalid input event")?;
        Ok(lookup(handle)?.input(generation, event).into())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_padFeedback(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let feedback = lookup(handle)?.pad_feedback(generation);
        Ok(env.new_string(feedback.to_string())?.into_raw())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_clipboard(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    text: JString,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let action = if text.is_null() {
            ClipboardAction::Read
        } else {
            ClipboardAction::Write(string(env, &text)?)
        };
        let reply = lookup(handle)?.clipboard(generation, action)?;
        reply.map(|text| Ok(env.new_string(text)?.into_raw())).transpose().map(|value| value.unwrap_or_default())
    })
}

/// The host's offered file as JSON, or null when it offers none.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_fileOffered(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        Ok(match lookup(handle)?.offered_file(generation)? {
            Some(offer) => env.new_string(offer)?.into_raw(),
            None => std::ptr::null_mut(),
        })
    })
}

/// A job sending the app's snapshot at `path`.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_fileJobSend(env: JNIEnv, _: JObject, path: JString) -> jlong {
    call(env, 0, |env| Ok(add_job(FileJob::send(std::path::Path::new(&string(env, &path)?))?)))
}

/// A job receiving the exact offer `offer` into the app's staging `directory`.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_fileJobReceive(
    env: JNIEnv,
    _: JObject,
    offer: JString,
    directory: JString,
) -> jlong {
    call(env, 0, |env| {
        let offer = serde_json::from_str(&string(env, &offer)?).context("invalid file offer")?;
        Ok(add_job(FileJob::receive(offer, std::path::Path::new(&string(env, &directory)?))))
    })
}

/// Runs or resumes a job on the session's stream, blocking: true when it finished, false when the
/// connection dropped (run it again on the next stream). Throws when it failed or was stopped.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_fileJobRun(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    id: jlong,
) -> jboolean {
    call(env, 0, |_| {
        let job = job(id)?;
        Ok(u8::from(lookup(handle)?.run_file_job(generation, &job)?))
    })
}

/// The job's stage (0 moving, 1 waiting for the host), bytes done and total.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_fileJobProgress(env: JNIEnv, _: JObject, id: jlong) -> jni::sys::jlongArray {
    call(env, std::ptr::null_mut(), |env| {
        let job = job(id)?;
        let values = [i64::from(job.stage.load(Ordering::Relaxed)), job.done.load(Ordering::Relaxed) as i64, job.job.total() as i64];
        let array = env.new_long_array(3)?;
        env.set_long_array_region(&array, 0, &values)?;
        Ok(array.into_raw())
    })
}

/// The name of the item the job moves.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_fileJobName(env: JNIEnv, _: JObject, id: jlong) -> jstring {
    call(env, std::ptr::null_mut(), |env| Ok(env.new_string(job(id)?.job.name())?.into_raw()))
}

/// Stops a running job at its next chunk.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_fileJobStop(_: JNIEnv, _: JObject, id: jlong) {
    if let Ok(job) = job(id) { job.stop.store(true, Ordering::Relaxed); }
}

/// Ends a job that isn't running, on the host too while the session's stream is live, and
/// forgets it. Also frees a finished one.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_fileJobEnd(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    id: jlong,
) {
    call(env, (), |_| {
        let Some(job) = JOBS.lock().unwrap().remove(&id) else { return Ok(()) };
        job.stop.store(true, Ordering::Relaxed);
        let live = lookup(handle).ok().and_then(|session| session.live_peer(generation).ok());
        job.job.cancel(live.as_ref().map(|(peer, epoch)| (peer.as_ref(), *epoch)));
        Ok(())
    })
}

/// The host's clipboard in one array, as `RichClip.decode` reads it: the kind (1 plain text, 2 PNG,
/// 3 HTML), the plain text's length as a big-endian u32 (all ones for none), the plain text, then
/// the data: UTF-8 text, the PNG or UTF-8 HTML.
fn framed_clip(content: ClipboardContent) -> Vec<u8> {
    let (kind, data, plain) = match content {
        ClipboardContent::Text(text) => (1, text.into_bytes(), None),
        ClipboardContent::Png(bytes) => (2, bytes, None),
        ClipboardContent::Html { html, plain_text } => (3, html.into_bytes(), plain_text),
    };
    let mut framed = vec![kind];
    match plain {
        Some(text) => {
            framed.extend((text.len() as u32).to_be_bytes());
            framed.extend(text.into_bytes());
        }
        None => framed.extend(u32::MAX.to_be_bytes()),
    }
    framed.extend(data);
    framed
}

/// Null when the host's clipboard is empty or holds nothing it can send.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_clipboardReadRich(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
) -> jbyteArray {
    call(env, std::ptr::null_mut(), |env| {
        Ok(match lookup(handle)?.clipboard_read_rich(generation)? {
            Some(content) => env.byte_array_from_slice(&framed_clip(content))?.into_raw(),
            None => std::ptr::null_mut(),
        })
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_clipboardWriteRich(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    kind: jint,
    data: JByteArray,
    plain_text: JString,
) {
    call(env, (), |env| {
        let bytes = env.convert_byte_array(&data)?;
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).context("clipboard text is not valid UTF-8");
        let content = match kind {
            1 => ClipboardContent::Text(text(bytes)?),
            2 => ClipboardContent::Png(bytes),
            3 => ClipboardContent::Html {
                html: text(bytes)?,
                plain_text: if plain_text.is_null() { None } else { Some(string(env, &plain_text)?) },
            },
            _ => anyhow::bail!("unknown kind of clipboard content"),
        };
        lookup(handle)?.clipboard_write_rich(generation, content)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_chat(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    after: jlong,
    text: JString,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let action = if text.is_null() {
            ChatAction::Since(u64::try_from(after).context("invalid chat cursor")?)
        } else {
            ChatAction::Post(string(env, &text)?)
        };
        let reply = lookup(handle)?.chat(generation, action)?;
        Ok(env.new_string(serde_json::to_string(&reply)?)?.into_raw())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_refresh(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
) -> jboolean {
    call(env, 0, |_| Ok(lookup(handle)?.refresh(generation).into()))
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_stop(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
) {
    call(env, (), |_| {
        let session = SESSIONS.lock().unwrap().get(&handle).cloned();
        if let Some(session) = session {
            session.stop(generation);
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_close(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
) {
    call(env, (), |_| {
        let session = SESSIONS.lock().unwrap().remove(&handle);
        if let Some(session) = session {
            session.close();
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_profiles(
    env: JNIEnv,
    _: JObject,
    directory: JString,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let dir = PathBuf::from(string(env, &directory)?);
        let mut hosts = streetlight_client_core::store::KnownHosts::load(&dir).hosts;
        hosts.sort_by_key(|host| std::cmp::Reverse(host.last_used));
        output(env, serde_json::to_value(hosts)?)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_editProfile(
    env: JNIEnv,
    _: JObject,
    directory: JString,
    fingerprint: JString,
    alias: JString,
    endpoint: JString,
) -> jboolean {
    call(env, 0, |env| {
        let dir = PathBuf::from(string(env, &directory)?);
        let fingerprint = string(env, &fingerprint)?;
        let mut hosts = streetlight_client_core::store::KnownHosts::load(&dir);
        if !hosts.edit(
            &fingerprint,
            &string(env, &alias)?,
            &string(env, &endpoint)?,
        ) {
            return Ok(0);
        }
        hosts.save(&dir)?;
        Ok(1)
    })
}

/// Wakes a saved host. The name of the other host that sent the packet, or empty when this device did.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_wakeProfile(
    env: JNIEnv,
    _: JObject,
    directory: JString,
    fingerprint: JString,
    name: JString,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let dir = PathBuf::from(string(env, &directory)?);
        let (fingerprint, name) = (string(env, &fingerprint)?, string(env, &name)?);
        let through = match streetlight_client_core::wake::wake(&dir, &fingerprint, &name)? {
            streetlight_client_core::wake::Sent::Here => String::new(),
            streetlight_client_core::wake::Sent::Through(other) => other,
        };
        Ok(env.new_string(through)?.into_raw())
    })
}

/// Measures the network to a saved host, as JSON. Takes about four seconds.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_testNetwork(
    env: JNIEnv,
    _: JObject,
    directory: JString,
    fingerprint: JString,
    name: JString,
) -> jstring {
    call(env, std::ptr::null_mut(), |env| {
        let dir = PathBuf::from(string(env, &directory)?);
        let (fingerprint, name) = (string(env, &fingerprint)?, string(env, &name)?);
        let test = streetlight_client_core::network_test::test_saved(&dir, &fingerprint, &name)?;
        Ok(env.new_string(serde_json::to_string(&test)?)?.into_raw())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_forgetProfile(
    env: JNIEnv,
    _: JObject,
    directory: JString,
    fingerprint: JString,
) -> jboolean {
    call(env, 0, |env| {
        let dir = PathBuf::from(string(env, &directory)?);
        let fingerprint = string(env, &fingerprint)?;
        let mut hosts = streetlight_client_core::store::KnownHosts::load(&dir);
        if hosts.get(&fingerprint).is_none() {
            return Ok(0);
        }
        hosts.remove(&fingerprint);
        hosts.save(&dir)?;
        streetlight_client_core::games::Games::forget(&dir, &fingerprint)?;
        Ok(1)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_streetlight_android_RustBindings_setBitrate(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    generation: jlong,
    kbps: jint,
) -> jboolean {
    call(env, 0, |_| {
        ensure!((1_000..=100_000).contains(&kbps), "invalid bitrate");
        let session = lookup(handle)?;
        let state = session.state.lock().unwrap();
        if !state.running || state.generation != generation {
            return Ok(0);
        }
        let Some(peer) = &state.peer else {
            return Ok(0);
        };
        peer.set_bitrate(kbps as u32);
        Ok(1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framed_clips_carry_the_plain_text_only_with_formatted_text() {
        assert_eq!(framed_clip(ClipboardContent::Text("hi".into())), [1, 255, 255, 255, 255, b'h', b'i']);
        assert_eq!(framed_clip(ClipboardContent::Html { html: "<b>".into(), plain_text: Some("b".into()) }),
            [3, 0, 0, 0, 1, b'b', b'<', b'b', b'>']);
    }
}
