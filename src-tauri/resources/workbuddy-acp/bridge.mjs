import * as path from "node:path"
import * as os from "node:os"
import { runAcpRelay, WorkBuddyStartupError } from "./relay.mjs"
import {
  startWorkbuddyNative,
  WORKBUDDY_DESKTOP_REQUIRED,
} from "./workbuddyNative.mjs"
import { WorkbuddyHostConnection } from "./workbuddyHost.mjs"

function startupError(error) {
  switch (error.code) {
    case WORKBUDDY_DESKTOP_REQUIRED:
      return new WorkBuddyStartupError(error.message, -32603, {
        code: WORKBUDDY_DESKTOP_REQUIRED,
      })
    case "E_DISCOVERY_MISSING":
    case "E_DISCOVERY_INCOMPLETE":
    case "E_HANDSHAKE_TIMEOUT":
    case "E_DISCONNECTED":
      return new WorkBuddyStartupError(
        "WorkBuddy 的本机连接已断开。请确认 WorkBuddy 已登录，然后重试。",
        -32000
      )
    case "E_SOCKET_FORBIDDEN":
      return new WorkBuddyStartupError(
        "WorkBuddy 拒绝了本机连接。请使用同一 Windows 用户和相同的运行权限打开两个软件。"
      )
    case "E_ENDPOINT_UNTRUSTED":
    case "E_PROTOCOL_ERROR":
    case "E_SERVER_PROOF_INVALID":
    case "E_REQUEST_PIPE_UNAVAILABLE":
      return new WorkBuddyStartupError(
        "当前 WorkBuddy 的本机接口校验失败。请确认 WorkBuddy 版本兼容。"
      )
  }
  if (["AbortError", "TimeoutError"].includes(error.name)) {
    return new WorkBuddyStartupError(
      "等待 WorkBuddy 就绪已超时或取消。请确认已完成登录，然后重试。",
      -32000
    )
  }
  if (String(error.message).includes("原账号模型目录不可用")) {
    return new WorkBuddyStartupError(
      "WorkBuddy 的账号模型列表不可用。请在 WorkBuddy 内确认登录。",
      -32000
    )
  }
  return new WorkBuddyStartupError(
    "WorkBuddy 无法启动本地会话。请确认 WorkBuddy 已登录并运行。"
  )
}

async function openWorkBuddy(publish, disconnect, signal) {
  if (process.platform !== "win32") {
    throw new WorkBuddyStartupError("此版本的 WorkBuddy 集成支持 Windows。")
  }

  const home = os.homedir()
  const configDir = process.env.WORKBUDDY_HOME || path.join(home, ".workbuddy")
  const dataDir =
    process.env.CODEG_DATA_DIR ||
    path.join(
      process.env.APPDATA || path.join(home, "AppData", "Roaming"),
      "app.codeg"
    )
  const runtimeDir = path.join(dataDir, "workbuddy", "workers")
  const script = path.join(
    path.dirname(process.execPath),
    "resources",
    "app.asar.unpacked",
    "cli",
    "bin",
    "codebuddy"
  )
  const readySignal = AbortSignal.any([signal, AbortSignal.timeout(40_000)])
  let worker
  let host

  try {
    worker = await startWorkbuddyNative(
      configDir,
      script,
      process.cwd(),
      process.execPath,
      [script, "--serve", "--permission-mode", "default"],
      runtimeDir,
      readySignal
    )
    host = await WorkbuddyHostConnection.connect(
      worker.endpoint,
      publish,
      disconnect,
      {
        Authorization: "Bearer " + worker.authToken,
      }
    )
    return {
      send: (message) => host.send(message),
      async dispose() {
        try {
          await host.dispose()
        } finally {
          await worker.dispose()
        }
      },
    }
  } catch (error) {
    await worker?.dispose()
    throw startupError(error)
  }
}

process.once("SIGTERM", () => process.stdin.destroy())
process.once("SIGINT", () => process.stdin.destroy())
await runAcpRelay(process.stdin, process.stdout, openWorkBuddy)
