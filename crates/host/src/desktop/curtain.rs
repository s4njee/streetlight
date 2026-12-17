//! KDE output state and session-owned evdev grabs.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use evdev::Device;
use serde_json::Value;
use streetlight_proto::control::CurtainMode;

pub(super) struct Curtain {
    keep: Vec<String>,
    hidden: BTreeMap<String, Output>,
    input: Option<LocalInput>,
}

#[derive(Clone)]
struct Output {
    id: u64,
    name: String,
    x: i64,
    y: i64,
    priority: u64,
}

impl Curtain {
    pub(super) fn begin(
        mode: CurtainMode,
        keep: Vec<String>,
        arrange: &mut Command,
    ) -> Result<Self> {
        let mut curtain = Self {
            keep,
            hidden: BTreeMap::new(),
            input: (!mode.local_input).then(LocalInput::default),
        };
        if let Some(input) = &mut curtain.input {
            input.refresh()?;
        }
        curtain.hide(arrange)?;
        Ok(curtain)
    }

    /// Also covers a keyboard, mouse, or monitor connected during a stream.
    pub(super) fn refresh(&mut self) -> Result<()> {
        if let Some(input) = &mut self.input {
            input.refresh()?;
        }
        self.hide(&mut Command::new("kscreen-doctor"))
    }

    fn hide(&mut self, arrange: &mut Command) -> Result<()> {
        let active = outputs(true)?;
        ensure!(
            self.keep
                .iter()
                .all(|name| active.iter().any(|output| &output.name == name)),
            "KWin lost a curtain capture output"
        );
        let mut changed = arrange.get_args().next().is_some();
        for output in active {
            if self.keep.contains(&output.name) {
                continue;
            }
            arrange.arg(format!("output.{}.disable", output.id));
            self.hidden.entry(output.name.clone()).or_insert(output);
            changed = true;
        }
        if changed {
            command(arrange).context("blanking local displays")?;
            ensure!(
                outputs(true)?
                    .iter()
                    .all(|output| self.keep.contains(&output.name)),
                "KWin left a local display enabled"
            );
        }
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        let mut arrange = Command::new("kscreen-doctor");
        for output in outputs(false)? {
            if let Some(previous) = self.hidden.get(&output.name) {
                arrange
                    .arg(format!("output.{}.enable", output.id))
                    .arg(format!(
                        "output.{}.position.{},{}",
                        output.id, previous.x, previous.y
                    ))
                    .arg(format!(
                        "output.{}.priority.{}",
                        output.id, previous.priority
                    ));
            }
        }
        if arrange.get_args().next().is_some() {
            command(&mut arrange)?;
        }
        Ok(())
    }
}

impl Drop for Curtain {
    fn drop(&mut self) {
        if !self.hidden.is_empty()
            && let Err(error) = self.restore()
        {
            tracing::error!(%error, "could not restore KWin outputs after curtain mode");
        }
    }
}

fn outputs(enabled_only: bool) -> Result<Vec<Output>> {
    let value: Value = serde_json::from_slice(&command(Command::new("kscreen-doctor").arg("-j"))?)?;
    value["outputs"]
        .as_array()
        .context("KWin did not report its outputs")?
        .iter()
        .filter(|out| {
            out["connected"].as_bool() == Some(true)
                // KScreen omits "enabled" for screencast-owned outputs.
                && (!enabled_only || out["enabled"].as_bool() != Some(false))
        })
        .map(|out| {
            Ok(Output {
                id: out["id"].as_u64().context("KWin output has no id")?,
                name: out["name"]
                    .as_str()
                    .context("KWin output has no name")?
                    .to_owned(),
                x: out["pos"]["x"].as_i64().unwrap_or_default(),
                y: out["pos"]["y"].as_i64().unwrap_or_default(),
                priority: out["priority"].as_u64().unwrap_or_default().max(1),
            })
        })
        .collect()
}

#[derive(Default)]
struct LocalInput {
    known: HashSet<String>,
    grabbed: BTreeMap<String, Device>,
}

impl LocalInput {
    fn refresh(&mut self) -> Result<()> {
        let listed = bus(&[
            "get-property",
            "org.kde.KWin",
            "/org/kde/KWin/InputDevice",
            "org.kde.KWin.InputDeviceManager",
            "devicesSysNames",
        ])?;
        let listed = listed["data"]
            .as_array()
            .context("KWin did not list local input devices")?;
        let current: HashSet<_> = listed
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| {
                name.strip_prefix("event")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
            })
            .map(str::to_owned)
            .collect();
        self.grabbed.retain(|name, _| current.contains(name));
        for name in current.difference(&self.known) {
            if let Some(device) = capture_device(name)? {
                self.grabbed.insert(name.clone(), device);
            }
        }
        self.known = current;
        Ok(())
    }
}

fn capture_device(name: &str) -> Result<Option<Device>> {
    let sysfs = Path::new("/sys/class/input").join(name);
    if streetlight_input(&sysfs) {
        return Ok(None);
    }
    let object = format!("/org/kde/KWin/InputDevice/{name}");
    let properties = bus(&[
        "call",
        "org.kde.KWin",
        &object,
        "org.freedesktop.DBus.Properties",
        "GetAll",
        "s",
        "org.kde.KWin.InputDevice",
    ])?;
    let props = &properties["data"][0];
    ensure!(props.is_object(), "KWin did not describe {name}");
    let is = |property: &str| props[property]["data"].as_bool() == Some(true);
    let label = props["name"]["data"].as_str().unwrap_or(name);
    if !["keyboard", "pointer", "touch", "tabletTool"]
        .iter()
        .any(|p| is(p))
        || matches!(
            label,
            "Power Button" | "Sleep Button" | "Lid Switch" | "Video Bus"
        )
    {
        return Ok(None);
    }
    let path = Path::new("/dev/input").join(name);
    let mut device = Device::open(&path).with_context(|| {
        format!(
            "curtain mode cannot open local input {label} at {}",
            path.display()
        )
    })?;
    device
        .grab()
        .with_context(|| format!("curtain mode cannot grab local input {label}"))?;
    Ok(Some(device))
}

fn streetlight_input(sysfs: &Path) -> bool {
    // Read the IDs before opening the node. uinput permission enables injection even on
    // systems that give this user no permission to open the resulting evdev outputs.
    let ids = sysfs.join("device/id");
    let id = |name: &str| {
        std::fs::read_to_string(ids.join(name))
            .ok()
            .and_then(|contents| u16::from_str_radix(contents.trim(), 16).ok())
    };
    id("bustype") == Some(evdev::BusType::BUS_VIRTUAL.0)
        && id("vendor") == Some(0x5354)
        && matches!(id("product"), Some(1..=3))
}

fn bus(args: &[&str]) -> Result<Value> {
    let output = command(
        Command::new("busctl")
            .args(["--user", "--timeout=2s", "--json=short"])
            .args(args),
    )?;
    Ok(serde_json::from_slice(&output)?)
}

pub(super) fn command(cmd: &mut Command) -> Result<Vec<u8>> {
    let result = cmd
        .output()
        .with_context(|| format!("running {:?}", cmd.get_program()))?;
    ensure!(
        result.status.success(),
        "{:?}: {}",
        cmd.get_program(),
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(result.stdout)
}
