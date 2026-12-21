use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use pipewire as pw;
use streetlight_proto::audio::Layout;

#[derive(Clone, Copy)]
pub(super) struct SinkLayout {
    pub(super) layout: Layout,
    pub(super) side_surround: bool,
}

fn position_layout(positions: &str) -> Option<SinkLayout> {
    let positions: Vec<_> = positions
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|part| !part.is_empty())
        .collect();
    let layout = Layout::from_channels(u8::try_from(positions.len()).ok()?)?;
    let has = |names: &[&str]| names.iter().all(|name| positions.contains(name));
    let rear = has(&["RL", "RR"]);
    let sides = has(&["SL", "SR"]);
    let front = has(&["FL", "FR"]);
    let surround_base = front && has(&["FC", "LFE"]);
    let valid = match layout {
        Layout::Stereo => front,
        Layout::Surround51 => surround_base && (rear || sides),
        Layout::Surround71 => surround_base && rear && sides,
    };
    valid.then_some(SinkLayout {
        layout,
        side_surround: sides && !rear,
    })
}

pub(super) fn default_sink() -> Option<SinkLayout> {
    default_sink_named().and_then(|(_, sink)| sink)
}

/// The default sink's node name, and its layout when it has one Streetlight knows.
pub(super) fn default_sink_named() -> Option<(String, Option<SinkLayout>)> {
    pw::init();
    let main_loop = pw::main_loop::MainLoopRc::new(None).ok()?;
    let context = pw::context::ContextRc::new(&main_loop, None).ok()?;
    let core = context.connect_rc(None).ok()?;
    let registry = core.get_registry_rc().ok()?;
    let nodes = Rc::new(RefCell::new(BTreeMap::<String, Option<SinkLayout>>::new()));
    let default = Rc::new(RefCell::new(None::<String>));
    let node_proxies = Rc::new(RefCell::new(Vec::new()));
    let metadata_proxy = Rc::new(RefCell::new(None));
    let registry_weak = registry.downgrade();
    let published_nodes = nodes.clone();
    let published_default = default.clone();
    let _registry_listener = registry
        .add_listener_local()
        .global(move |object| {
            use pw::types::ObjectType;
            let Some(props) = object.props else { return };
            let Some(registry) = registry_weak.upgrade() else {
                return;
            };
            if object.type_ == ObjectType::Node && props.get("media.class") == Some("Audio/Sink") {
                let Some(name) = props.get("node.name").map(str::to_owned) else {
                    return;
                };
                published_nodes.borrow_mut().insert(
                    name.clone(),
                    props.get("audio.position").and_then(position_layout),
                );
                if let Ok(node) = registry.bind::<pw::node::Node, _>(object) {
                    let layouts = published_nodes.clone();
                    let listener = node
                        .add_listener_local()
                        .info(move |info| {
                            if let Some(positions) =
                                info.props().and_then(|props| props.get("audio.position"))
                            {
                                layouts
                                    .borrow_mut()
                                    .insert(name.clone(), position_layout(positions));
                            }
                        })
                        .register();
                    node_proxies.borrow_mut().push((listener, node));
                }
            } else if object.type_ == ObjectType::Metadata
                && props.get("metadata.name") == Some("default")
                && let Ok(metadata) = registry.bind::<pw::metadata::Metadata, _>(object)
            {
                let default = published_default.clone();
                let listener = metadata
                    .add_listener_local()
                    .property(move |subject, key, _, value| {
                        if subject == pw::core::PW_ID_CORE && key == Some("default.audio.sink") {
                            *default.borrow_mut() = value
                                .and_then(|value| {
                                    serde_json::from_str::<serde_json::Value>(value).ok()
                                })
                                .and_then(|value| value.get("name")?.as_str().map(str::to_owned));
                        }
                        0
                    })
                    .register();
                *metadata_proxy.borrow_mut() = Some((listener, metadata));
            }
        })
        .register();
    let first = core.sync(0).ok()?;
    let second = Cell::new(None);
    let sync_core = core.clone();
    let done = main_loop.clone();
    let _roundtrip = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE {
                if seq == first {
                    // Wait for nodes and metadata bound while receiving the registry.
                    let pending = sync_core.sync(1).ok();
                    second.set(pending);
                    if pending.is_none() {
                        done.quit();
                    }
                } else if second.get() == Some(seq) {
                    done.quit();
                }
            }
        })
        .register();
    let timeout_loop = main_loop.clone();
    let timeout = main_loop.loop_().add_timer(move |_| timeout_loop.quit());
    timeout
        .update_timer(Some(Duration::from_millis(350)), None)
        .into_result()
        .ok()?;
    main_loop.run();

    let nodes = nodes.borrow();
    let default = default.borrow();
    let name = match default.as_deref() {
        Some(name) => name.to_owned(),
        None if nodes.len() == 1 => nodes.keys().next()?.clone(),
        _ => return None,
    };
    let sink = nodes.get(&name).copied().flatten();
    Some((name, sink))
}
