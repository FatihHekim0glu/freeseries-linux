// `npm run upgrade -- <args>`: builds the app and installs it over the installed one.
// Windows: scripts/upgrade.ps1 under pwsh. Elsewhere (Linux): ../scripts/upgrade.sh. The arguments pass through.
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const here = (path) => fileURLToPath(new URL(path, import.meta.url));
const win = process.platform === "win32";
const args = process.argv.slice(2);
const [command, argv] = win
  ? ["pwsh", ["-NoProfile", "-File", here("./upgrade.ps1"), ...args]]
  : ["bash", [here("../../scripts/upgrade.sh"), ...args]];
// Run from app/, where both scripts expect to be (the .ps1 changes to its parent itself).
const result = spawnSync(command, argv, { stdio: "inherit", cwd: here("..") });
process.exit(result.status ?? 1);
