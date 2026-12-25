//! A small client for RAWmakase's control socket (automation.md, protocol
//! version 1): one TCP connection, one JSON line each way. The window uses
//! it to read the app's state and apply the film presets.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Why the app can't be reached, so the window can say the right thing.
#[derive(Clone, Debug, PartialEq)]
pub enum Unreachable {
    /// `control.json` is missing: scripting is off (or the app never ran).
    ScriptingOff,
    /// The file is there but nothing answers: the app isn't running.
    NotRunning,
    /// Something else (a refused request, a protocol error).
    Error(String),
}

pub struct Control {
    data_dir: PathBuf,
    counter: AtomicU64,
}

/// What the window needs from one `state` reply.
#[derive(Clone, Debug, Default)]
pub struct AppState {
    pub mode: String,
    pub loaded: bool,
    pub busy: bool,
    /// The photo open in Develop: its catalog id and file path.
    pub photo: Option<(i64, PathBuf)>,
    /// The listed preset last applied to the open photo: (name, group).
    pub preset: Option<(String, String)>,
    /// Identifies the open photo's edit: changes with every edit, and with
    /// every run of the app (its revisions start over).
    pub edit_key: String,
    /// The edit is still on its way to the catalog.
    pub saving: bool,
    /// The photo's global Exposure, in EV — what the EI dial reads.
    pub exposure: f64,
    /// The edit's identity, for guarded writes: a `set` carrying these
    /// fails with `stale_target` instead of hitting a changed edit.
    pub generation: i64,
    pub revision: i64,
}

pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RAWMAKASE_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/RAWmakase")
    } else {
        home.join(".local/share/rawmakase")
    }
}

impl Control {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            counter: AtomicU64::new(1),
        }
    }

    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    fn connection(&self) -> Result<(u16, String), Unreachable> {
        let path = self.data_dir.join("control.json");
        let text = std::fs::read_to_string(&path).map_err(|_| Unreachable::ScriptingOff)?;
        let v: Value =
            serde_json::from_str(&text).map_err(|e| Unreachable::Error(e.to_string()))?;
        let port = v["port"].as_u64().ok_or(Unreachable::ScriptingOff)? as u16;
        let token = v["token"].as_str().unwrap_or_default().to_string();
        Ok((port, token))
    }

    /// One request, one reply. `body` carries `cmd` and its fields.
    pub fn request(&self, mut body: Value) -> Result<Value, Unreachable> {
        let (port, token) = self.connection()?;
        let stream = TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_millis(900),
        )
        .map_err(|_| Unreachable::NotRunning)?;
        stream.set_read_timeout(Some(Duration::from_secs(8))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(3))).ok();
        body["protocol"] = json!(1);
        body["token"] = json!(token);
        body["request_id"] = json!(format!(
            "hb-film-{}",
            self.counter.fetch_add(1, Ordering::Relaxed)
        ));
        let mut writer = stream
            .try_clone()
            .map_err(|e| Unreachable::Error(e.to_string()))?;
        let mut line =
            serde_json::to_string(&body).map_err(|e| Unreachable::Error(e.to_string()))?;
        line.push('\n');
        writer
            .write_all(line.as_bytes())
            .map_err(|_| Unreachable::NotRunning)?;
        let mut reply = String::new();
        BufReader::new(stream)
            .read_line(&mut reply)
            .map_err(|e| Unreachable::Error(format!("no reply: {e}")))?;
        let v: Value =
            serde_json::from_str(&reply).map_err(|e| Unreachable::Error(e.to_string()))?;
        if v["ok"].as_bool() == Some(true) {
            Ok(v)
        } else {
            let code = v["code"].as_str().unwrap_or("error");
            let msg = v["error"].as_str().unwrap_or("the app refused the request");
            Err(Unreachable::Error(format!("{code}: {msg}")))
        }
    }

    fn parse_state(v: &Value) -> AppState {
        let state = if v.get("mode").is_some() {
            v
        } else {
            &v["state"]
        };
        let photo = match (state["photo_id"].as_i64(), state["photo"].as_str()) {
            (Some(id), Some(path)) if !path.is_empty() => Some((id, PathBuf::from(path))),
            _ => None,
        };
        // The listed preset last applied: a name string today; accept an
        // object with name and group too.
        let preset = match &state["preset"] {
            Value::String(s) if !s.is_empty() => Some((s.clone(), String::new())),
            Value::Object(p) => p.get("name").and_then(Value::as_str).map(|name| {
                (
                    name.to_string(),
                    p.get("group")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                )
            }),
            _ => None,
        };
        AppState {
            mode: state["mode"].as_str().unwrap_or_default().into(),
            loaded: state["loaded"].as_bool().unwrap_or(false),
            busy: state["busy"].as_bool().unwrap_or(false),
            photo,
            preset,
            edit_key: hb_film::preset::uuid32(
                &json!([
                    state["generation"],
                    state["revision"],
                    state["values"],
                    state["tone_curve"],
                    state["masks"],
                ])
                .to_string(),
            ),
            saving: matches!(state["save_state"].as_str(), Some("pending" | "saving")),
            exposure: state["values"]["exposure"].as_f64().unwrap_or(0.0),
            generation: state["generation"].as_i64().unwrap_or(0),
            revision: state["revision"].as_i64().unwrap_or(0),
        }
    }

    /// Mixes the app's run into the edit key, as [`Self::state`] does, so
    /// a reply's state slots in beside polled ones.
    fn pid_keyed(&self, mut state: AppState) -> AppState {
        let pid = hb_film::preset::app_pid(&self.data_dir).unwrap_or(0);
        state.edit_key = hb_film::preset::uuid32(&format!("{pid}|{}", state.edit_key));
        state
    }

    /// The catalog the app has open, holding the photo's edit.
    pub fn catalog(&self) -> PathBuf {
        std::fs::read(self.data_dir.join("session.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["last_path"].as_str().map(PathBuf::from))
            .filter(|p| p.extension().is_some_and(|e| e == "rawmakase"))
            .unwrap_or_else(|| self.data_dir.join("Photos.rawmakase"))
    }

    pub fn state(&self) -> Result<AppState, Unreachable> {
        let v = self.request(json!({"cmd": "state"}))?;
        Ok(self.pid_keyed(Self::parse_state(&v)))
    }

    /// Sets the photo's global Exposure (the EI dial), guarded by the
    /// edit identity read with it: a stale target fails instead of
    /// landing on a different edit. The reply's state comes back so the
    /// window can show the result without waiting for the next poll.
    pub fn set_exposure(
        &self,
        value: f64,
        photo_id: i64,
        generation: i64,
        revision: i64,
    ) -> Result<AppState, Unreachable> {
        let v = self.request(json!({
            "cmd": "set",
            "param": "exposure",
            "value": value,
            "target": {
                "photo_id": photo_id,
                "generation": generation,
                "revision": revision,
            },
        }))?;
        Ok(self.pid_keyed(Self::parse_state(&v)))
    }

    /// The groups the app's loaded preset list has, for the
    /// installed-but-needs-restart distinction. `None` while the list is
    /// still loading at the app's startup.
    pub fn preset_groups(&self) -> Result<Option<Vec<String>>, Unreachable> {
        match self.request(json!({"cmd": "presets"})) {
            Ok(v) => {
                let presets = v["result"]["presets"]
                    .as_array()
                    .or_else(|| v["presets"].as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut groups: Vec<String> = presets
                    .iter()
                    .filter_map(|p| p["group"].as_str().map(str::to_string))
                    .collect();
                groups.sort();
                groups.dedup();
                Ok(Some(groups))
            }
            Err(Unreachable::Error(e)) if e.starts_with("not_ready") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Applies a preset by name within a group, as the Presets panel
    /// would: one History step on the open photo.
    pub fn apply_preset(&self, name: &str, group: &str) -> Result<(), Unreachable> {
        self.request(json!({"cmd": "preset", "name": name, "group": group}))?;
        Ok(())
    }
}
