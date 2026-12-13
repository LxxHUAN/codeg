#!/usr/bin/env python3
"""Check the fork's runtime and packaging invariants after an upstream merge.

Run with Python 3 from any directory. Pass --parent twice to also verify the
migration registries of a particular pair of Git revisions. The database option
is read-only and should point at a disposable copy.
"""

import argparse
from pathlib import Path
import re
import sqlite3
import subprocess

TAURI = Path(__file__).resolve().parent.parent
ROOT = TAURI.parent
CRATES = TAURI / "crates"
ACP = CRATES / "codeg-acp/src"
HISTORY = CRATES / "codeg-history/src"
CORE = CRATES / "codeg-core/src"
SCHEMA = CRATES / "codeg-db-schema/src/db/migration/mod.rs"
WEB = ROOT / "src"
WORKBENCH = WEB / "components/workbench"


def read(path):
    return path.read_text(encoding="utf-8")


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def check_sidecars():
    banned = {
        "codeg", "codeg-core", "codeg-acp", "codeg-history", "codeg-db-schema",
        "sea-orm", "rusqlite", "axum", "portable-pty", "agent-client-protocol",
        "tauri", "wry",
    }
    for pkg in ("codeg-mcp", "codeg-cli", "codeg-computer-helper"):
        tree = subprocess.check_output(
            ["cargo", "tree", "--locked", "-p", pkg, "-e", "normal,build",
             "--prefix", "none", "--format", "{p}"],
            cwd=TAURI, text=True,
        )
        deps = {line.split()[0] for line in tree.splitlines() if line.strip()}
        require(pkg in deps, f"No cargo tree for {pkg}")
        require(not banned & deps, f"{pkg} unexpectedly pulls in {sorted(banned & deps)}")
        print(f"{pkg}: {len(deps)} packages, dependency boundary OK")


def check_export(directory):
    index = directory / "index.html"
    require(index.is_file(), f"Missing exported home page: {index}")
    size = index.stat().st_size
    total = sum(path.stat().st_size for path in directory.rglob("*") if path.is_file())
    print(f"Static export: {size:,} bytes for index.html, {total:,} bytes total")
    require(0 < size < 150_000, "Expected index.html below 150 KB")
    require(size < total < 100 * 1024 * 1024, "Expected full static export below 100 MiB")


def check_frontend():
    layout = read(WEB / "app/layout.tsx")
    require("<AppI18nProvider" in layout and "NextIntlClientProvider" not in layout
            and "messages=" not in layout, "RootLayout inlines messages")
    routes = read(WORKBENCH / "workbench-route-pages.tsx")
    content = read(WORKBENCH / "workbench-content.tsx")
    require('from "next/dynamic"' in routes and "lazyWorkbenchPages" in content,
            "Missing dynamic route loader")
    for key in ("automations", "canvas", "forge", "groupChat", "harness",
                "tasks", "todo", "tokenUsage", "extension", "usageLimits"):
        loader = re.search(rf'{key}:\s*\(\)\s*=>\s*import\("([^"]+)"\)', routes)
        require(loader and f'from "{loader[1]}"' not in content, f"Eager page: {key}")
    bubble = read(WEB / "components/message/selection-action-bubble.tsx")
    require("overlayHostHidden" in bubble and "document.hidden" in bubble,
            "Hidden selection overlay still active")
    require("trackTodoGoal" in read(WEB / "lib/api.ts"), "Missing TODO opt-out")
    print("Locale loading, lazy workbench pages and hidden overlay OK")


def migrations(source):
    return re.findall(r"Box::new\((m\d{8}_\w+)::Migration\)", source)


def check_schema(parents, database):
    names = migrations(read(SCHEMA))
    require(len(names) >= 91 and names == sorted(set(names)),
            "Incomplete, duplicate or unordered migration registry")
    for rev in parents:
        def at_revision(path):
            return subprocess.run(["git", "show", f"{rev}:{path}"], cwd=ROOT,
                                  capture_output=True, encoding="utf-8")
        old = at_revision(SCHEMA.relative_to(ROOT).as_posix())
        if old.returncode:
            old = at_revision("src-tauri/src/db/migration/mod.rs")
        manifest = migrations(old.stdout)
        require(not old.returncode and manifest, f"Migration registry not found at {rev}")
        missing = set(manifest) - set(names)
        require(not missing, f"Missing migrations from {rev}: {sorted(missing)}")
    if database:
        with sqlite3.connect(database.resolve().as_uri() + "?mode=ro", uri=True) as db:
            applied = {row[0] for row in db.execute("SELECT version FROM seaql_migrations")}
        missing = applied - set(names)
        require(not missing, f"Unknown applied migrations: {sorted(missing)}")
        print(f"{len(applied)} applied migrations accounted for")
    print(f"{len(names)} ordered migrations, checked {len(parents)} parent registries")


def check_api_registration():
    router = read(TAURI / "src/web/router.rs")
    handler = read(TAURI / "src/invoke_handler.rs")
    routes = re.findall(r'\.route\(\s*"(/[^"]+)"', router)
    commands = re.findall(r"^\s*crate::(?:\w+::)+(\w+),", handler, re.M)
    require(len(routes) == len(set(routes)), "Duplicate web route")
    require(len(commands) == len(set(commands)), "Duplicate desktop command")
    for module in ("group_chat", "todo"):
        names = set(re.findall(
            r"pub (?:async )?fn ((?:group_chat|ensure_group_chat|todo)_\w+)\(",
            read(TAURI / f"src/commands/{module}.rs"),
        ))
        missing = {name for name in names if name not in commands or "/" + name not in routes}
        require(names and not missing, f"{module}: missing IPC or HTTP route {sorted(missing)}")
        print(f"{module}: {len(names)} registered on desktop and web")


def check_runtime():
    require("tauri::generate_context!" in read(TAURI / "src/main.rs")
            and "tauri::generate_context!" not in read(TAURI / "src/lib.rs"),
            "Keep Tauri context generation in the binary")
    require("/STACK:16777216" in read(TAURI / "build.rs")
            and "--stage-dir" in read(TAURI / "scripts/prepare-sidecars.mjs"),
            "Missing Windows stack or sidecar staging support")
    registry = read(CORE / "acp/registry.rs")
    require("AgentType::WorkBuddy" in registry and "ANTIGRAVITY_CLI_VERSION" in registry,
            "Missing WorkBuddy or Antigravity CLI version")
    commands = read(ACP / "commands/acp.rs")
    require(re.search(r"fn resolve_system_agent_binary_for\b[^{]*\{\s*"
                      r"if agent_type == AgentType::WorkBuddy", commands)
            and "fn resolve_system_agent_binary_for_in" in commands
            and "fn resolve_launchable_binary_for" in commands, "Agent discovery regression")
    parser = read(HISTORY / "parsers/antigravity.rs")
    for part in ("super::sanitize_text(&mut text)", "parent_task.and_then",
                 "user_input_text(user_input).and_then(sanitized_input)", "user_input.media"):
        require(part in parser, f"Missing Antigravity input handling: {part}")
    for path in (ACP / "group_chat.rs", ACP / "group_chat/send.rs",
                 ACP / "acp/todo_turn_queue.rs", CORE / "todo_fs.rs",
                 CORE / "todo_sync.rs", HISTORY / "todo_sync.rs"):
        require(path.is_file(), f"Missing runtime module {path}")
    print("Desktop packaging, agent discovery, history, group chat and TODO modules OK")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--parent", action="append", default=[])
    parser.add_argument("--database", type=Path)
    parser.add_argument("--export-dir", type=Path, help="Check sizes after a static build")
    args = parser.parse_args()
    check_runtime()
    check_api_registration()
    check_frontend()
    if args.export_dir:
        check_export(args.export_dir)
    check_schema(args.parent, args.database)
    check_sidecars()
