#!/usr/bin/env node
//
// Prepare Tauri sidecars before `tauri build` / `tauri dev` consume them.
//
// What it does:
//   1. Resolves the target triple — `--target <triple>` arg, or
//      `TAURI_TARGET_TRIPLE` env, or the host's `rustc -vV` host triple.
//   2. Runs one `cargo build --release -p codeg-mcp -p codeg-computer-helper
//      -p codeg-cli` for that triple from `src-tauri/`: each sidecar is a
//      workspace package of its own under `src-tauri/apps/`.
//   3. Copies each produced binary to
//      `src-tauri/binaries/<bin>-<triple>{.exe}` so Tauri's externalBin
//      bundler picks it up under its bare name at install time.
//   4. For a macOS target, also wraps the helper in an app of its own,
//      `src-tauri/binaries/codeg-computer-helper.app`, which the bundle
//      carries as `Contents/Helpers/codeg-computer-helper.app` (see
//      `tauri.macos.conf.json`). macOS charges an executable's permissions to
//      the app bundle it sits in: a helper beside codeg in `Contents/MacOS/`
//      would hold codeg's — every agent's shell's — and none of its own.
//
// `codeg-computer-helper` takes its trust anchors from the environment at
// compile time (`CODEG_COMPUTER_PEER_REQUIREMENT`): the release workflow sets
// it for the macOS builds, and a local build without it is a development
// helper that says so. Nothing here sets or defaults it.
//
// Why a separate script (not inline in beforeBuildCommand / GitHub Actions):
//   - Cross-compile in release.yml passes `--target <triple>` so we honour
//     the matrix triple rather than rebuilding for the host.
//   - Local `pnpm tauri dev` / `pnpm tauri build` invoke it without args and
//     get a host-triple build, so the externalBin lookup still finds a file.
//   - `--stage-dir <path>` builds from the lockfile and stages loose binaries
//     for local validation. It does not publish binaries or wrap/sign an app.
//   - Skippable: set `CODEG_SKIP_SIDECAR=1` when iterating on the frontend
//     and you don't care about delegation or computer use: a development
//     codeg refuses a computer helper built from other sources than its own,
//     so after a change under `src-tauri/apps/codeg-computer-helper/` or
//     `src-tauri/crates/codeg-protocol/src/computer/` run this script once
//     (it is what rebuilds the helper) and restart `pnpm tauri dev`.
//
// Intentionally Node-only (no shell): runs identically on macOS, Linux,
// Windows GitHub runners.

import { execFileSync } from "node:child_process"
import {
  existsSync,
  copyFileSync,
  mkdirSync,
  chmodSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs"
import { dirname, isAbsolute, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"
import process from "node:process"

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url))
const SRC_TAURI = resolve(SCRIPT_DIR, "..")
const BINARIES_DIR = join(SRC_TAURI, "binaries")
// Every sidecar in `bundle.externalBin`, in the order they are built. Each is
// the binary of the workspace package of the same name (`src-tauri/apps/`).
// (On macOS the helper is bundled as an app instead; see `stageHelperApp`.)
const BIN_NAMES = ["codeg-mcp", "codeg-computer-helper", "codeg-cli"]
const HELPER = "codeg-computer-helper"
const HELPER_APP = join(BINARIES_DIR, `${HELPER}.app`)

function log(msg) {
  console.log(`[prepare-sidecars] ${msg}`)
}

function die(msg) {
  console.error(`[prepare-sidecars][ERROR] ${msg}`)
  process.exit(1)
}

function parseArgs(argv) {
  const args = { target: null, stageDir: null }
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]
    if (a === "--target" && argv[i + 1]) {
      args.target = argv[++i]
    } else if (a.startsWith("--target=")) {
      args.target = a.slice("--target=".length)
    } else if (a === "--stage-dir") {
      const dir = argv[++i]
      if (!dir || dir.startsWith("--")) die("--stage-dir requires a directory")
      args.stageDir = resolve(dir)
    }
  }
  return args
}

function resolveHostTriple() {
  try {
    const out = execFileSync("rustc", ["-vV"], { encoding: "utf8" })
    const line = out.split(/\r?\n/).find((l) => l.startsWith("host:"))
    if (!line) throw new Error("rustc -vV missing host: line")
    return line.replace(/^host:\s*/, "").trim()
  } catch (e) {
    die(`cannot determine host triple via rustc -vV: ${e.message}`)
  }
}

function readCargoMetadata(locked) {
  try {
    const metadata = JSON.parse(
      execFileSync(
        "cargo",
        [
          "metadata",
          "--no-deps",
          "--format-version",
          "1",
          ...(locked ? ["--locked"] : []),
        ],
        {
          cwd: SRC_TAURI,
          encoding: "utf8",
          maxBuffer: 8 * 1024 * 1024,
        }
      )
    )
    if (
      typeof metadata?.target_directory !== "string" ||
      !isAbsolute(metadata.target_directory)
    ) {
      throw new Error(
        "cargo metadata did not return an absolute target_directory"
      )
    }
    return metadata
  } catch (e) {
    die(`cannot determine Cargo output directory: ${e.message}`)
  }
}

function buildForLocalStage(cargoArgs) {
  const metadata = readCargoMetadata(true)
  const manifestPath = realpathSync(join(SRC_TAURI, "Cargo.toml"))
  const codeg = metadata.packages.find(
    (pkg) => realpathSync(pkg.manifest_path) === manifestPath
  )
  if (!codeg) die("cargo metadata did not include the Codeg package")
  // Each binary must come from its own workspace member at the app version.
  // A similarly named target from another package is not a staging candidate.
  const packageIds = new Map()
  for (const name of BIN_NAMES) {
    const manifest = realpathSync(join(SRC_TAURI, "apps", name, "Cargo.toml"))
    const pkg = metadata.packages.find(
      (p) => p.name === name && realpathSync(p.manifest_path) === manifest
    )
    if (
      !pkg ||
      !metadata.workspace_members.includes(pkg.id) ||
      pkg.version !== codeg.version
    ) {
      die(`expected workspace member ${name} at version ${codeg.version}`)
    }
    packageIds.set(name, pkg.id)
  }
  const output = execFileSync(
    "cargo",
    [...cargoArgs, "--message-format=json-render-diagnostics"],
    {
      cwd: SRC_TAURI,
      encoding: "utf8",
      stdio: ["inherit", "pipe", "inherit"],
      maxBuffer: 32 * 1024 * 1024,
    }
  )
  const built = new Map()
  for (const line of output.split(/\r?\n/).filter(Boolean)) {
    const message = JSON.parse(line)
    if (
      message.reason === "compiler-artifact" &&
      message.target.kind.includes("bin") &&
      packageIds.get(message.target.name) === message.package_id &&
      BIN_NAMES.includes(message.target.name) &&
      message.executable
    ) {
      if (built.has(message.target.name)) {
        die(`multiple executable artifacts for ${message.target.name}`)
      }
      built.set(message.target.name, message.executable)
    }
  }
  if (built.size !== BIN_NAMES.length) {
    die(
      `cargo did not report all sidecar executables for codeg ${codeg.version}`
    )
  }
  return { built, packageVersion: codeg.version }
}

// The helper as an app: its Info.plist (identifier `app.codeg.computer-helper`,
// no Dock icon), its executable, codeg's icon. Sealed ad hoc, so a bundle
// signed around it accepts it; release.yml signs it again with the Developer
// ID before `tauri build`.
function stageHelperApp(built) {
  const version = JSON.parse(
    readFileSync(join(SRC_TAURI, "tauri.conf.json"), "utf8")
  ).version
  const plist = readFileSync(
    join(SRC_TAURI, "macos", `${HELPER}.plist`),
    "utf8"
  ).replaceAll("{{version}}", version)
  rmSync(HELPER_APP, { recursive: true, force: true })
  const contents = join(HELPER_APP, "Contents")
  mkdirSync(join(contents, "MacOS"), { recursive: true })
  mkdirSync(join(contents, "Resources"), { recursive: true })
  writeFileSync(join(contents, "Info.plist"), plist)
  const exe = join(contents, "MacOS", HELPER)
  copyFileSync(built, exe)
  chmodSync(exe, 0o755)
  copyFileSync(
    join(SRC_TAURI, "icons", "icon.icns"),
    join(contents, "Resources", "icon.icns")
  )
  if (process.platform === "darwin") {
    execFileSync("codesign", ["--force", "--sign", "-", HELPER_APP], {
      stdio: "inherit",
    })
  } else {
    log(`not on macOS: ${HELPER_APP} is left unsigned`)
  }
  log(`helper app staged at ${HELPER_APP}`)
}

function main() {
  const { target: cliTarget, stageDir } = parseArgs(process.argv.slice(2))
  if (!stageDir && process.env.CODEG_SKIP_SIDECAR === "1") {
    log("CODEG_SKIP_SIDECAR=1 — skipping sidecar preparation")
    log(
      "computer use refuses a helper older than its sources " +
        "(src-tauri/apps/codeg-computer-helper/); " +
        "run `pnpm tauri:prepare-sidecars` after changing it"
    )
    return
  }

  const target =
    cliTarget || process.env.TAURI_TARGET_TRIPLE || resolveHostTriple()
  const isWindows = target.includes("windows")
  const ext = isWindows ? ".exe" : ""
  if (stageDir) {
    mkdirSync(stageDir, { recursive: true })
    if (
      existsSync(BINARIES_DIR) &&
      realpathSync(stageDir).toLowerCase() ===
        realpathSync(BINARIES_DIR).toLowerCase()
    ) {
      die("--stage-dir must be separate from the Tauri binaries directory")
    }
  }

  log(`target triple: ${target}`)
  log(`building ${BIN_NAMES.join(", ")} (--release)`)

  // cargo build needs to run from src-tauri so it resolves the workspace
  // manifest and shares the swatinem/rust-cache key with other cargo
  // invocations. The sidecar packages do not depend on the app's package, so
  // none of the Tauri runtime deps (Linux WebKit / Windows WebView2) is built
  // and they cross-compile cleanly. One cargo invocation for all three, so
  // they share one dependency build; each package's default features are what
  // its binary needs (the helper's executor is its default `exec`).
  const cargoArgs = [
    "build",
    "--release",
    ...(stageDir ? ["--locked"] : []),
    ...BIN_NAMES.flatMap((name) => ["-p", name]),
    "--target",
    target,
  ]

  if (stageDir) {
    const { built, packageVersion } = buildForLocalStage(cargoArgs)
    for (const name of BIN_NAMES) {
      const dest = join(stageDir, `${name}-${target}${ext}`)
      copyFileSync(built.get(name), dest)
      if (!isWindows) chmodSync(dest, 0o755)
      log(`sidecar staged at ${dest}`)
    }
    writeFileSync(
      join(stageDir, ".codeg-sidecar-build.json"),
      JSON.stringify({ packageVersion, target, packages: BIN_NAMES })
    )
    return
  }

  execFileSync("cargo", cargoArgs, { stdio: "inherit", cwd: SRC_TAURI })

  // Cargo resolves CARGO_TARGET_DIR and build.target-dir (including relative
  // configuration paths). The binaries need not live under src-tauri/target.
  const targetDirectory = readCargoMetadata(false).target_directory
  mkdirSync(BINARIES_DIR, { recursive: true })
  for (const name of BIN_NAMES) {
    const built = join(targetDirectory, target, "release", `${name}${ext}`)
    if (!existsSync(built)) {
      die(`expected ${built} after cargo build, but it does not exist`)
    }
    const dest = join(BINARIES_DIR, `${name}-${target}${ext}`)
    copyFileSync(built, dest)
    if (!isWindows) {
      // copyFileSync preserves modes on POSIX, but be explicit for tarball
      // sources that may strip the +x bit.
      chmodSync(dest, 0o755)
    }
    log(`sidecar staged at ${dest}`)
    if (name === HELPER && target.includes("apple-darwin")) {
      stageHelperApp(built)
    }
  }
}

main()
