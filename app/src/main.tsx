import React from "react";
import ReactDOM from "react-dom/client";
import "./styles.css";
import App from "./App";
import ResizeEdges from "./ResizeEdges";
import { platform } from "./platform";
import { transport, onConnection, onQuit, githubAutoEq, mockAgent, mockHeadset, mockApps, mockEngine, mockHotkeys, mockInfo, mockLog, mockMic, mockSetup, mockStartup, mockTray, mockWindow, tauriAgent, tauriHeadset, tauriApps, tauriEngine, tauriHotkeys, tauriInfo, tauriLog, tauriMic, tauriSetup, tauriStartup, tauriTray, tauriWindow } from "./api";
import { chooseSettings, daemonDown } from "./store";

const inTauri = "__TAURI_INTERNALS__" in window;
// Linux with the daemon's settings: the daemon's settings.json is the one store (Windows: localStorage as ever).
const settings = await chooseSettings();
const [engine, win, log, startup, setup, info, hotkeys, apps, agent, headset, mic, tray] = inTauri
  ? await Promise.all([tauriEngine(), tauriWindow(), tauriLog(), tauriStartup(), tauriSetup(), tauriInfo(), tauriHotkeys(), tauriApps(), tauriAgent(), tauriHeadset(), tauriMic(), tauriTray()])
  : [mockEngine(), mockWindow(), mockLog(), mockStartup(), mockSetup(), mockInfo(), mockHotkeys(), mockApps(), mockAgent(), mockHeadset(), mockMic(), mockTray()];

// Linux: the daemon can go away and come back (a PipeWire restart exits it with 75, systemd restarts it).
// Calls fail while it is down and the page has no state to repair, so a reconnect reloads the page.
if (inTauri && platform === "linux") {
  // A page that found no daemon (it was down at launch) is only a placeholder: reload on the first connection.
  let down = daemonDown;
  void onConnection((state) => {
    if (state === "reconnecting") down = true;
    else if (down) location.reload();
  });
  if (daemonDown) {
    // The "connected" event may have come before the listener above: ask once more.
    void transport().then((invoke) => invoke("hello", { client: "ui" })).then(() => location.reload(), () => {});
  }
  void onQuit(() => (win.destroy ?? win.close)()); // the daemon is quitting: the client exits with its window (Stage 2)
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    {platform === "linux" && <ResizeEdges win={win} />}
    <App engine={engine} win={win} log={log} startup={startup} setup={setup} info={info} hotkeys={hotkeys} apps={apps} agent={agent} headset={headset} mic={mic} tray={tray} autoStart={!(inTauri && import.meta.env.DEV)} autoEq={githubAutoEq()} settings={settings} />
  </React.StrictMode>,
);
