//! Linux: PipeWire (also serves PulseAudio apps through pipewire-pulse).
//!
//! The capture stream is created without autoconnect. A registry listener watches for playback
//! streams (`Stream/Output/Audio`) belonging to the chosen app and links their output ports to the
//! stream's FL/FR inputs. Browsers open one stream per tab and apps recreate streams when playback
//! restarts, so links are added and dropped as those streams come and go.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::utils::dict::DictRef;
use pw::types::ObjectType;

use super::{AudioApp, CHANNELS, SAMPLE_RATE, SampleFn};

const PLAYBACK_CLASS: &str = "Stream/Output/Audio";

fn connect() -> Result<(pw::main_loop::MainLoopRc, pw::context::ContextRc, pw::core::CoreRc)> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).context("creating PipeWire loop")?;
    let context = pw::context::ContextRc::new(&mainloop, None).context("creating PipeWire context")?;
    let core = context
        .connect_rc(None)
        .map_err(|_| anyhow!("per-application audio needs PipeWire, which is not running"))?;
    Ok((mainloop, context, core))
}

/// The app a playback stream belongs to, if `props` describe one.
fn playback_app(props: &DictRef) -> Option<AudioApp> {
    if props.get("media.class")? != PLAYBACK_CLASS {
        return None;
    }
    let key = props
        .get("application.process.binary")
        .or_else(|| props.get("application.name"))?
        .to_string();
    let name = props.get("application.name").unwrap_or(&key).to_string();
    let pid = props.get("application.process.id").and_then(|p| p.parse().ok()).unwrap_or(0);
    Some(AudioApp { key, name, pid })
}

/// Run the loop until the server has answered everything sent so far (or two seconds pass).
fn roundtrip(mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) -> Result<()> {
    let pending = core.sync(0).context("syncing with PipeWire")?;
    let ml = mainloop.downgrade();
    let _done = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == pending
                && let Some(ml) = ml.upgrade()
            {
                ml.quit();
            }
        })
        .register();
    let ml = mainloop.downgrade();
    let timer = mainloop.loop_().add_timer(move |_| {
        if let Some(ml) = ml.upgrade() {
            ml.quit();
        }
    });
    let _ = timer.update_timer(Some(Duration::from_secs(2)), None);
    mainloop.run();
    Ok(())
}

pub fn list_apps() -> Result<Vec<AudioApp>> {
    let (mainloop, _context, core) = connect()?;
    let registry = core.get_registry_rc().context("reading the PipeWire registry")?;
    let apps = Rc::new(RefCell::new(Vec::new()));
    let found = apps.clone();
    let _listener = registry
        .add_listener_local()
        .global(move |g| {
            if g.type_ == ObjectType::Node
                && let Some(app) = g.props.and_then(playback_app)
            {
                found.borrow_mut().push(app);
            }
        })
        .register();
    roundtrip(&mainloop, &core)?;
    Ok(apps.take())
}

struct Running {
    stop: Option<pw::channel::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn start(app: &AudioApp, on_samples: SampleFn) -> Result<Box<dyn Send>> {
    let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<()>>(1);
    let (stop_tx, stop_rx) = pw::channel::channel::<()>();
    let key = app.key.clone();
    let thread = thread::Builder::new()
        .name("app-audio-pw".into())
        .spawn(move || {
            if let Err(e) = run(key, on_samples, stop_rx, &ready_tx) {
                let _ = ready_tx.try_send(Err(e));
            }
        })
        .context("spawning PipeWire thread")?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(Box::new(Running { stop: Some(stop_tx), thread: Some(thread) })),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            let _ = stop_tx.send(());
            Err(anyhow!("PipeWire did not respond"))
        }
    }
}

struct PortInfo {
    node: u32,
    output: bool,
    channel: String,
}

/// What the registry has told us so far, and the links we made from it.
struct Graph {
    key: String,
    own_name: String,
    own_node: Option<u32>,
    app_nodes: HashSet<u32>,
    ports: HashMap<u32, PortInfo>,
    links: HashMap<(u32, u32), pw::link::Link>,
}

impl Graph {
    fn add(&mut self, id: u32, type_: &ObjectType, props: &DictRef) {
        match type_ {
            ObjectType::Node => {
                if props.get("node.name") == Some(self.own_name.as_str()) {
                    self.own_node = Some(id);
                } else if playback_app(props).is_some_and(|a| a.key == self.key) {
                    self.app_nodes.insert(id);
                }
            }
            ObjectType::Port => {
                let (Some(node), Some(dir)) = (
                    props.get("node.id").and_then(|n| n.parse().ok()),
                    props.get("port.direction"),
                ) else {
                    return;
                };
                let channel = props.get("audio.channel").unwrap_or("").to_string();
                self.ports.insert(id, PortInfo { node, output: dir == "out", channel });
            }
            _ => {}
        }
    }

    fn remove(&mut self, id: u32) {
        self.app_nodes.remove(&id);
        if self.own_node == Some(id) {
            self.own_node = None;
        }
        self.ports.remove(&id);
        self.links.retain(|&(o, i), _| o != id && i != id);
    }

    /// Port pairs that should be linked: each of the app's outputs to our input of the same
    /// channel (mono to both).
    fn wanted(&self) -> Vec<(u32, u32, u32, u32)> {
        let Some(own) = self.own_node else { return Vec::new() };
        let inputs: Vec<(u32, &str)> = self
            .ports
            .iter()
            .filter(|(_, p)| p.node == own && !p.output)
            .map(|(&id, p)| (id, p.channel.as_str()))
            .collect();
        let mut out = Vec::new();
        for (&oid, p) in &self.ports {
            if !p.output || !self.app_nodes.contains(&p.node) {
                continue;
            }
            for &(iid, ich) in &inputs {
                if p.channel == ich || p.channel == "MONO" {
                    out.push((p.node, oid, own, iid));
                }
            }
        }
        out
    }

    fn relink(&mut self, core: &pw::core::CoreRc) {
        for (onode, oport, inode, iport) in self.wanted() {
            if self.links.contains_key(&(oport, iport)) {
                continue;
            }
            let link = core.create_object::<pw::link::Link>(
                "link-factory",
                &properties! {
                    "link.output.node" => onode.to_string(),
                    "link.output.port" => oport.to_string(),
                    "link.input.node" => inode.to_string(),
                    "link.input.port" => iport.to_string(),
                    "object.linger" => "false",
                },
            );
            match link {
                Ok(l) => {
                    self.links.insert((oport, iport), l);
                }
                Err(e) => eprintln!("app audio: linking ports {oport} -> {iport} failed: {e}"),
            }
        }
    }
}

/// Fixed capture format: 32-bit float, 48 kHz, FL/FR. PipeWire converts whatever the app plays.
fn format_param() -> Result<Vec<u8>> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE);
    info.set_channels(CHANNELS as u32);
    let mut position = [0u32; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    Ok(spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| anyhow!("building audio format: {e:?}"))?
    .0
    .into_inner())
}

fn run(
    key: String,
    on_samples: SampleFn,
    stop: pw::channel::Receiver<()>,
    ready: &crossbeam_channel::Sender<Result<()>>,
) -> Result<()> {
    let (mainloop, _context, core) = connect()?;
    let registry = core.get_registry_rc().context("reading the PipeWire registry")?;

    let own_name = format!("clip-forge-app-audio-{}", std::process::id());
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "clip-forge-app-audio",
        properties! {
            "media.type" => "Audio",
            "media.category" => "Capture",
            "node.name" => own_name.clone(),
            "node.description" => "Record Smithy (application audio)",
            "node.autoconnect" => "false",
        },
    )
    .context("creating PipeWire capture stream")?;

    let _stream_listener = stream
        .add_local_listener_with_user_data((on_samples, Vec::<f32>::new()))
        .process(|stream, (out, scratch)| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let Some(data) = buffer.datas_mut().first_mut() else { return };
            let (offset, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
            let Some(bytes) = data.data() else { return };
            let Some(bytes) = bytes.get(offset..offset + size) else { return };
            scratch.clear();
            scratch.extend(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)));
            out(scratch);
        })
        .register()
        .context("listening to the capture stream")?;

    let format = format_param()?;
    let mut params = [spa::pod::Pod::from_bytes(&format).ok_or_else(|| anyhow!("invalid audio format"))?];
    stream
        .connect(spa::utils::Direction::Input, None, pw::stream::StreamFlags::MAP_BUFFERS, &mut params)
        .context("connecting the capture stream")?;

    let graph = Rc::new(RefCell::new(Graph {
        key,
        own_name,
        own_node: None,
        app_nodes: HashSet::new(),
        ports: HashMap::new(),
        links: HashMap::new(),
    }));
    let (g_add, g_rm, core_add) = (graph.clone(), graph.clone(), core.clone());
    let _registry_listener = registry
        .add_listener_local()
        .global(move |g| {
            if let Some(props) = g.props {
                let mut graph = g_add.borrow_mut();
                graph.add(g.id, &g.type_, props);
                graph.relink(&core_add);
            }
        })
        .global_remove(move |id| g_rm.borrow_mut().remove(id))
        .register();

    let ml = mainloop.downgrade();
    let _stop = stop.attach(mainloop.loop_(), move |()| {
        if let Some(ml) = ml.upgrade() {
            ml.quit();
        }
    });

    let _ = ready.send(Ok(()));
    mainloop.run();

    graph.borrow_mut().links.clear();
    let _ = stream.disconnect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> Graph {
        Graph {
            key: "firefox".into(),
            own_name: "me".into(),
            own_node: Some(1),
            app_nodes: HashSet::from([10, 20]),
            ports: HashMap::new(),
            links: HashMap::new(),
        }
    }

    fn port(node: u32, output: bool, channel: &str) -> PortInfo {
        PortInfo { node, output, channel: channel.into() }
    }

    #[test]
    fn links_channels_pairwise_across_every_app_stream() {
        let mut g = graph();
        g.ports.insert(2, port(1, false, "FL"));
        g.ports.insert(3, port(1, false, "FR"));
        g.ports.insert(11, port(10, true, "FL"));
        g.ports.insert(12, port(10, true, "FR"));
        g.ports.insert(21, port(20, true, "MONO"));
        g.ports.insert(31, port(30, true, "FL")); // another app
        let mut w: Vec<_> = g.wanted().into_iter().map(|(_, o, _, i)| (o, i)).collect();
        w.sort();
        assert_eq!(w, [(11, 2), (12, 3), (21, 2), (21, 3)]);
    }

    #[test]
    fn a_lone_input_port_only_takes_its_own_channel() {
        // Our ports register one at a time; FR must not land on FL while FR is still unknown.
        let mut g = graph();
        g.ports.insert(2, port(1, false, "FL"));
        g.ports.insert(11, port(10, true, "FL"));
        g.ports.insert(12, port(10, true, "FR"));
        let w: Vec<_> = g.wanted().into_iter().map(|(_, o, _, i)| (o, i)).collect();
        assert_eq!(w, [(11, 2)]);
    }

    #[test]
    fn nothing_to_link_before_our_node_appears() {
        let mut g = graph();
        g.own_node = None;
        g.ports.insert(11, port(10, true, "FL"));
        assert!(g.wanted().is_empty());
    }
}
