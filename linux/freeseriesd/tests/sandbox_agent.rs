//! WP25 acceptance: the agent's tools run in the daemon, with no UI process (plan §11.8, Stage 2).
//! Ignored by default; inside the PipeWire sandbox, on the development instance (its own free agent-port pair):
//!
//! ```sh
//! tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_agent -- --ignored --test-threads=1
//! ```
//!
//! `tools/list` and `initialize` are the TypeScript export byte for byte; `get_state`, `set_eq`,
//! `use_preset`, `save_preset`, `set_mic`, `listen` and the AutoEq tools (`curl` against a `file://` tree)
//! answer from the daemon's settings and engine over real `curl` requests; `ear_test` and `compare_presets`
//! start the UI (a recording stand-in for the binary) on the right page. No window ever connects.
#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use freeseriesd::ipc::client::Client;
use serde_json::{Value, json};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const HEADPHONES: &str = "pw:test.headphones";

/// The agent-port pair of this test process: two adjacent free ports picked once, handed to every daemon as
/// FREESERIES_AGENT_PORT (installed = base, dev = base + 1). The sandbox shares the host network, so fixed
/// 47630/47631 would collide with the user's FreeSeries and with a second CI run.
fn agent_base() -> u16 {
    static BASE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    *BASE.get_or_init(|| {
        loop {
            let a = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let p = a.local_addr().unwrap().port();
            if (1024..65535).contains(&p)
                && std::net::TcpListener::bind(("127.0.0.1", p + 1)).is_ok()
            {
                return p;
            }
        }
    })
}

/// The dev instance's MCP port.
fn port() -> u16 {
    agent_base() + 1
}
const AGENT: &str = "tests/fixtures/policy/agent/linux";

fn sandbox() -> PathBuf {
    let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("run inside run.sh"));
    assert!(!run.starts_with("/run/user"), "refusing the live session");
    PathBuf::from(std::env::var_os("SANDBOX_DIR").expect("run inside run.sh"))
}

fn socket() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join("freeseries-dev/daemon.sock")
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/{AGENT}/{name}", env!("CARGO_MANIFEST_DIR")))
        .unwrap()
        .trim_end()
        .to_string()
}

struct Daemon {
    child: Child,
    ctl: Client,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            // SAFETY: plain kill(2) on our own child.
            unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(3);
            while Instant::now() < until && self.child.try_wait().ok().flatten().is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Daemon {
    fn ok(&mut self, cmd: &str, args: Value) -> Value {
        self.ctl
            .call(cmd, args)
            .unwrap_or_else(|e| panic!("{cmd}: {}", e.text()))
    }
}

fn start_daemon(ui: &str, autoeq: &str) -> Daemon {
    let log = std::fs::File::create(sandbox().join("freeseriesd.log")).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_freeseriesd"))
        .arg("run")
        .env("FREESERIES_INSTANCE", "dev")
        .env("FREESERIES_AGENT_PORT", agent_base().to_string())
        .env_remove("JOURNAL_STREAM")
        // Neither area is owned yet; the switches run them in the daemon for this test.
        .env("FREESERIES_PLAN_FORCE", "1")
        .env("FREESERIES_AGENT_FORCE", "1")
        .env("FREESERIES_UI", ui)
        .env("FREESERIES_AUTOEQ_BASE", autoeq)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let mut child = Some(child);
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if let Ok((ctl, _)) = Client::connect(&socket()) {
            return Daemon {
                child: child.take().unwrap(),
                ctl,
            };
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.take().unwrap().kill();
    panic!("the daemon did not answer within 10 s");
}

fn wait_for(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + limit;
    while !f() {
        assert!(Instant::now() < until, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `curl` as an agent runs it: the reply body and the HTTP status.
fn curl(token: Option<&str>, body: &str) -> (u16, String) {
    let mut cmd = Command::new("curl");
    cmd.args([
        "-s",
        "-m",
        "20",
        "-o",
        "-",
        "-w",
        "\n%{http_code}",
        "-X",
        "POST",
        "--data-binary",
        body,
    ]);
    if let Some(t) = token {
        cmd.args(["-H", &format!("Authorization: Bearer {t}")]);
    }
    cmd.arg(format!("http://127.0.0.1:{}/mcp", port()));
    let out = cmd.output().expect("curl");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (body, code) = text.rsplit_once('\n').unwrap();
    (code.parse().unwrap(), body.to_string())
}

fn rpc(method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string()
}

/// A `tools/call`: the reply's `isError` and the tool's text.
fn tool(name: &str, args: Value) -> (bool, String) {
    let (code, body) = curl(
        Some(TOKEN),
        &rpc("tools/call", json!({"name": name, "arguments": args})),
    );
    assert_eq!(code, 200, "{name}: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    (
        v["result"]["isError"].as_bool().unwrap(),
        v["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string(),
    )
}

fn good(name: &str, args: Value) -> Value {
    let (err, text) = tool(name, args);
    assert!(!err, "{name}: {text}");
    serde_json::from_str(&text).unwrap()
}

fn settings_file() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap()).join("freeseries-dev/settings.json")
}

/// A `file://` AutoEq tree with one headphone.
fn autoeq_tree() -> String {
    let root = sandbox().join("autoeq");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("INDEX.md"),
        "# index\n- [Sennheiser HD 650](./oratory1990/over-ear/Sennheiser%20HD%20650) by oratory1990\n- [Sennheiser HD 600](./oratory1990/over-ear/Sennheiser%20HD%20600) by oratory1990\n",
    )
    .unwrap();
    for name in ["Sennheiser HD 650", "Sennheiser HD 600"] {
        let dir = root.join("oratory1990/over-ear").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{name} ParametricEQ.txt")),
            "Preamp: -4.0 dB\nFilter 1: ON PK Fc 105 Hz Gain 2.5 dB Q 0.70\nFilter 2: ON PK Fc 2000 Hz Gain -3.0 dB Q 2.00\n",
        )
        .unwrap();
    }
    format!("file://{}", root.display())
}

/// A stand-in for the UI binary: it records its arguments and exits.
fn fake_ui() -> (String, PathBuf) {
    let log = sandbox().join("ui-launches");
    let exe = sandbox().join("fake-ui.sh");
    std::fs::write(
        &exe,
        format!("#!/bin/sh\necho \"$@\" >> {}\n", log.display()),
    )
    .unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    (exe.display().to_string(), log)
}

fn launches(log: &PathBuf) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn the_tools_answer_from_the_daemon_with_no_ui() {
    let (ui, ui_log) = fake_ui();
    let autoeq = autoeq_tree();
    // Setup, once: the channel sinks exist (what setup does). No window, no plan.
    {
        let mut d = start_daemon(&ui, &autoeq);
        d.ok("install_device", json!({}));
        d.ok("add_channel_device", json!({}));
        d.ok("add_channel_device", json!({}));
    }
    let flat = json!({ "preampDb": 0.0, "bands": [] });
    let channel = |preset: &Value| json!({"volume": 1.0, "muted": false, "presetName": "Flat", "preset": preset});
    let file = settings_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        json!({
            "source": null,
            "outputs": [{ "id": HEADPHONES, "name": "Arctis Nova Pro Wireless" }],
            "running": true, "autoSwitch": true, "chosen": null,
            "channels": { "main": channel(&flat), "media": channel(&flat), "chat": channel(&flat) },
            "balance": 0.0, "bypass": false, "loud": false, "library": [],
        })
        .to_string(),
    )
    .unwrap();
    let mut d = start_daemon(&ui, &autoeq);
    wait_for("the engine plays", Duration::from_secs(10), || {
        d.ok("snapshot", json!({}))["status"]["output"] == HEADPHONES
    });

    // Access off: nothing listens. On: the door is the daemon's own.
    assert!(curl_refused());
    let url = d.ok("set_agent", json!({"enabled": true, "token": TOKEN}));
    assert_eq!(url, format!("http://127.0.0.1:{}/mcp", port()));
    assert_eq!(curl(None, &rpc("ping", json!({}))).0, 401);

    // tools/list and initialize are the TypeScript export, byte for byte.
    let (code, body) = curl(Some(TOKEN), &rpc("tools/list", json!({})));
    assert_eq!(code, 200);
    assert_eq!(
        body,
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"tools":{}}}}}"#,
            fixture("tools_list.json")
        )
    );
    let (code, body) = curl(
        Some(TOKEN),
        &rpc("initialize", json!({"protocolVersion": "2025-11-25"})),
    );
    assert_eq!(code, 200);
    assert!(
        body.contains(&format!(
            r#""instructions":{}}}}}"#,
            fixture("instructions.json")
        )),
        "{body}"
    );
    assert!(body.contains(r#""version":"#));

    // get_state: from the settings and the graph.
    let state = good("get_state", json!({}));
    assert_eq!(state["audio"], "running", "{state}");
    let mut keys: Vec<&str> = state["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys[0], "main");
    keys.sort();
    assert_eq!(keys, ["chat", "main", "media"]);
    assert_eq!(state["output"]["device"], "Arctis Nova Pro Wireless");

    // set_eq writes the settings (the plan area plays them) and get_state sees it.
    let set = good(
        "set_eq",
        json!({"channel": "main", "name": "Agent test", "bands": [{"type": "peak", "fc": 1000, "gain_db": 4, "q": 1}]}),
    );
    assert_eq!(set["applied"]["bands"][0]["fc"], 1000.0);
    let stored = d.ok("state_get", json!({}));
    let main = stored["settings"]["channels"]["main"].clone();
    let main = if main.is_null() {
        stored["channels"]["main"].clone()
    } else {
        main
    };
    assert_eq!(main["presetName"], "Agent test", "{stored}");
    assert_eq!(main["preset"]["bands"][0]["gainDb"], 4.0);
    let state = good("get_state", json!({}));
    assert_eq!(sound_of(&state, "main"), "Agent test");

    // Presets: save, use, and the built-ins.
    good("save_preset", json!({"name": "Mine", "channel": "main"}));
    good(
        "use_preset",
        json!({"channel": "media", "name": "Bass boost"}),
    );
    let state = good("get_state", json!({}));
    assert_eq!(sound_of(&state, "media"), "Bass boost");
    let (err, text) = tool(
        "use_preset",
        json!({"channel": "media", "name": "no such preset"}),
    );
    assert!(err && text.contains("no preset"), "{text}");

    // The mic: set_mic writes the settings; get_mic reports.
    good("set_mic", json!({"strength": 0.5}));
    let mic = good("get_mic", json!({}));
    assert_eq!(mic["noise_removal_strength"], 0.5, "{mic}");

    // listen answers from the engine's analyser after the requested time, without blocking the daemon.
    let t0 = Instant::now();
    let l = std::thread::spawn(|| tool("listen", json!({"seconds": 1})));
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        good_ping() < Duration::from_millis(500),
        "the daemon answers while listen runs"
    );
    let (err, text) = l.join().unwrap();
    assert!(!err, "{text}");
    assert!(t0.elapsed() >= Duration::from_millis(1000));

    // AutoEq with no UI: the daemon downloads (curl, file://), then answers.
    let found = good("search_headphones", json!({"query": "hd 650"}));
    assert_eq!(found["matches"][0], "Sennheiser HD 650", "{found}");
    let used = good(
        "use_headphone_correction",
        json!({"name": "Sennheiser HD 650"}),
    );
    assert_eq!(used["headphone_correction"], "Sennheiser HD 650", "{used}");
    let state = good("get_state", json!({}));
    assert_eq!(
        state["output"]["headphone_correction"], "Sennheiser HD 650",
        "{state}"
    );
    assert!(good("use_headphone_correction", json!({}))["headphone_correction"].is_null());
    // Two calls at once for different headphones both finish (neither replaces the other's download).
    let a = std::thread::spawn(|| {
        tool(
            "use_headphone_correction",
            json!({"name": "Sennheiser HD 650"}),
        )
    });
    let b = std::thread::spawn(|| {
        tool(
            "use_headphone_correction",
            json!({"name": "Sennheiser HD 600"}),
        )
    });
    for r in [a.join().unwrap(), b.join().unwrap()] {
        assert!(!r.0, "{}", r.1);
    }
    good("use_headphone_correction", json!({}));

    // The recorder: the ear test and a blind comparison start the UI on their pages.
    // Start-up may have started the window itself; the tools have asked for no page yet.
    assert!(!launches(&ui_log).contains("--page"));
    good("ear_test", json!({"open": true}));
    wait_for("the ear test page opens", Duration::from_secs(5), || {
        launches(&ui_log).contains("--page ear")
    });
    let started = good(
        "compare_presets",
        json!({"channel": "main", "a": "Flat", "b": "Bass boost"}),
    );
    let said = started["started"].as_str().unwrap();
    assert!(
        said.contains("Flat") && said.contains("Bass boost"),
        "{started}"
    );
    wait_for("the compare page opens", Duration::from_secs(5), || {
        launches(&ui_log).contains("--page compare")
    });
    assert!(good("get_state", json!({}))["comparison"].is_object());
    let ended = good("end_comparison", json!({"keep": 1}));
    let kept = ended["kept"].as_str().unwrap();
    assert!(kept == "Flat" || kept == "Bass boost", "{ended}");
    assert_eq!(ended[if ended["1"] == kept { "1" } else { "2" }], kept);
    let state = good("get_state", json!({}));
    assert!(state["comparison"].is_null());
    assert_eq!(sound_of(&state, "main"), kept, "{state}");

    // "Flat" is the way to reset a channel; it is not in the library (agent.ts special-cases it).
    good("use_preset", json!({"channel": "media", "name": "Flat"}));
    assert_eq!(sound_of(&good("get_state", json!({})), "media"), "Flat");

    // A rule for the playing output: use_preset-able names only, and the rule shows in the state.
    let rule = good(
        "set_device_preset",
        json!({"channel": "media", "name": "Bass boost"}),
    );
    assert!(
        rule["rule"].as_str().unwrap().contains("Bass boost"),
        "{rule}"
    );
    let stored = d.ok("state_get", json!({}));
    assert!(stored.to_string().contains("Bass boost"), "{stored}");

    // listen_mic samples the (passive) mic path and lets go again.
    let (err, text) = tool("listen_mic", json!({"seconds": 1}));
    assert!(!err || text.contains("mic"), "{text}");

    // Analysers: the agent's listen lingers 1.5 s and then goes back to what the window asked for. A window
    // on another page that never asked must not keep it on, with or without a window connected.
    let spectrum_on = |d: &mut Daemon| !d.ok("spectrum", json!({"bands": 32})).is_null();
    good("listen", json!({"seconds": 1}));
    std::thread::sleep(Duration::from_millis(2500));
    assert!(
        !spectrum_on(&mut d),
        "analyser off after the linger (no UI)"
    );
    let (mut ui, _) = Client::connect(&socket()).unwrap();
    ui.call("hello", json!({"client": "ui", "pid": 1})).unwrap();
    good("listen", json!({"seconds": 1}));
    std::thread::sleep(Duration::from_millis(2500));
    assert!(
        !spectrum_on(&mut d),
        "analyser off after the linger (window that never asked)"
    );
    // A window that did ask keeps it on; once it goes, a later listen leaves nothing behind.
    ui.call("set_analysing", json!({"on": true})).unwrap();
    good("listen", json!({"seconds": 1}));
    std::thread::sleep(Duration::from_millis(2500));
    assert!(spectrum_on(&mut d), "the window's own request stays");
    drop(ui);
    std::thread::sleep(Duration::from_millis(300));
    d.ok("set_analysing", json!({"on": false}));
    good("listen", json!({"seconds": 1}));
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!spectrum_on(&mut d), "off once the window is gone");
}

fn good_ping() -> Duration {
    let t = Instant::now();
    assert_eq!(curl(Some(TOKEN), &rpc("ping", json!({}))).0, 200);
    t.elapsed()
}

fn curl_refused() -> bool {
    std::net::TcpStream::connect(("127.0.0.1", port())).is_err()
}

fn sound_of(state: &Value, key: &str) -> Value {
    let c = state["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap();
    c["sound"].clone()
}

/// G1.3: in Stage 2 the endpoint follows `settings.agent` and `agentToken`; no `set_agent` is ever sent.
#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn the_endpoint_follows_the_settings() {
    let (ui, _log) = fake_ui();
    let autoeq = autoeq_tree();
    let mut d = start_daemon(&ui, &autoeq);
    let off = json!({ "url": null, "error": null });
    assert_eq!(d.ok("agent_status", json!({})), off);
    assert!(curl_refused());

    // A token that is too short is not accepted: nothing opens, and the status says why.
    d.ok(
        "settings_patch",
        json!({ "patch": { "agent": true, "agentToken": "short" } }),
    );
    assert!(curl_refused());
    assert_eq!(
        d.ok("agent_status", json!({}))["error"],
        "agent access needs a token"
    );

    d.ok(
        "settings_patch",
        json!({ "patch": { "agent": true, "agentToken": TOKEN } }),
    );
    assert_eq!(
        d.ok("agent_status", json!({})),
        json!({ "url": format!("http://127.0.0.1:{}/mcp", port()), "error": null })
    );
    let (code, body) = curl(
        Some(TOKEN),
        &rpc("initialize", json!({"protocolVersion": "2025-11-25"})),
    );
    assert_eq!(code, 200, "{body}");
    assert_eq!(curl(None, &rpc("ping", json!({}))).0, 401);

    // A settings change that leaves the agent keys alone does not touch the open endpoint.
    assert_eq!(curl(Some(TOKEN), &rpc("ping", json!({}))).0, 200);
    d.ok("settings_patch", json!({ "patch": { "bypass": false } }));
    assert_eq!(curl(Some(TOKEN), &rpc("ping", json!({}))).0, 200);

    d.ok("settings_patch", json!({ "patch": { "agent": false } }));
    wait_for("the port closes", Duration::from_secs(3), curl_refused);
    assert_eq!(d.ok("agent_status", json!({})), off);
}
