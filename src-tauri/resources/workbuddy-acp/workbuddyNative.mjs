// Adapted from Workbuddian (MIT), revision 51692e580b9b7a78b73660cd98b12737a39eb659.
// https://github.com/jiang198012/workbuddian — see LICENSE in this directory.
import * as fs from "fs"
import * as path from "path"
import { createServer } from "http"
import { spawn } from "child_process"
import { setTimeout as delay } from "node:timers/promises"
import { createHash, randomBytes, timingSafeEqual } from "crypto"
import { connectWorkbuddyBroker } from "./workbuddyBroker.mjs"
import { loadWorkbuddyModelConfig } from "./workbuddyModels.mjs"

export const WORKBUDDY_DESKTOP_REQUIRED = "workbuddy_desktop_required"

function desktopAutoLaunchDisabled() {
  const value = process.env.CODEG_WORKBUDDY_NO_AUTO_LAUNCH?.trim().toLowerCase()
  return value === "1" || value === "true"
}

function desktopRequired() {
  return Object.assign(new Error("Start WorkBuddy desktop and sign in."), {
    code: WORKBUDDY_DESKTOP_REQUIRED,
  })
}

const cancelled = () => new Error("WorkBuddy worker creation cancelled")
const brokerMissing = (error) =>
  [
    "E_DISCOVERY_MISSING",
    "E_DISCOVERY_INCOMPLETE",
    "E_SOCKET_UNAVAILABLE",
  ].includes(error?.code)

const brokerStarting = (error) =>
  brokerMissing(error) ||
  ["E_HANDSHAKE_TIMEOUT", "E_DISCONNECTED"].includes(error?.code)

export async function connectOrStartDesktop(
  connect,
  launch,
  signal,
  retryMs = 500
) {
  signal.throwIfAborted()
  try {
    return await connect()
  } catch (error) {
    signal.throwIfAborted()
    if (!brokerMissing(error)) throw error
  }
  signal.throwIfAborted()
  await launch()
  while (true) {
    await delay(retryMs, undefined, { signal })
    try {
      return await connect()
    } catch (error) {
      if (!brokerStarting(error)) throw error
    }
  }
}

export async function launchDesktop(runtime, spawnDesktop = spawn) {
  if (desktopAutoLaunchDisabled()) throw desktopRequired()
  if (!runtime) throw new Error("WorkBuddy desktop executable unavailable")
  const env = { ...process.env }
  delete env.ELECTRON_RUN_AS_NODE
  delete env.NODE_OPTIONS
  return new Promise((resolve, reject) => {
    const child = spawnDesktop(runtime.command, [], {
      cwd: path.dirname(runtime.command),
      env,
      detached: true,
      stdio: "ignore",
      windowsHide: true,
    })
    child.once("error", reject)
    child.once("spawn", () => {
      child.unref()
      resolve()
    })
  })
}
export function workbuddyNativeArgs(scriptPath, args, bundledScript) {
  return bundledScript
    ? [bundledScript, ...args.slice(args[0] === scriptPath ? 1 : 0)]
    : args
}
function ownedDirectory(dir, create = false) {
  if (create)
    fs.mkdirSync(dir, {
      recursive: true,
      mode: 0o700,
    })
  const stat = fs.lstatSync(dir)
  if (
    !stat.isDirectory() ||
    stat.isSymbolicLink() ||
    (process.getuid && stat.uid !== process.getuid()) ||
    (process.platform !== "win32" && stat.mode & 0o077)
  )
    throw new Error("WorkBuddy 本插件运行目录不可信")
}
export function installedRuntime(scriptPath) {
  try {
    scriptPath = fs.realpathSync(scriptPath)
  } catch {
    return null
  }
  const cli = path.resolve(path.dirname(scriptPath), "..")
  const script = path.join(cli, "bin", "codebuddy")
  try {
    if (!fs.statSync(script).isFile()) return null
  } catch {
    return null
  }
  if (process.platform === "darwin") {
    const contents = path.resolve(cli, "../../..")
    if (
      path.basename(contents) !== "Contents" ||
      !path.basename(path.dirname(contents)).endsWith(".app")
    )
      return null
    const command = path.join(contents, "MacOS", "Electron")
    try {
      if (fs.statSync(command).isFile())
        return {
          command,
          app: path.dirname(contents),
          script,
        }
    } catch {}
  } else if (process.platform === "win32") {
    for (const exe of ["WorkBuddy.exe", "WorkBuddyAI.exe"]) {
      const command = path.resolve(cli, "../../..", exe)
      try {
        if (fs.statSync(command).isFile())
          return {
            command,
            app: command,
            script,
          }
      } catch {}
    }
  }
  return null
}
export async function startWorkbuddyNative(
  configDir,
  scriptPath,
  cwd,
  command,
  args,
  runtimeDir,
  signal
) {
  if (signal?.aborted) throw cancelled()
  let proc
  let broker
  let exit
  let exited = false
  let connectionError
  let rejectEndpoint
  let disposing
  const sockets = new Set()
  const active = new Set()
  const nonce = randomBytes(32).toString("hex")
  const nonceBytes = Buffer.from(`Bearer ${nonce}`)
  const gatewayPassword = randomBytes(32).toString("hex")
  const server = createServer(async (req, res) => {
    const controller = new AbortController()
    active.add(controller)
    const abort = () => {
      if (!res.writableEnded) controller.abort()
    }
    res.on("close", abort)
    try {
      const auth = Buffer.from(
        typeof req.headers.authorization === "string"
          ? req.headers.authorization
          : ""
      )
      if (
        req.headers.origin ||
        auth.length !== nonceBytes.length ||
        !timingSafeEqual(auth, nonceBytes)
      ) {
        res.writeHead(401)
        res.end()
        return
      }
      if (
        !["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"].includes(
          req.method ?? ""
        ) ||
        !req.url?.startsWith("/") ||
        req.url.startsWith("//") ||
        /[\\\s#]/.test(req.url)
      ) {
        res.writeHead(400)
        res.end()
        return
      }
      const url = new URL(req.url, "http://127.0.0.1")
      if (
        !/^\/[A-Za-z0-9_./-]*$/.test(url.pathname) ||
        /(?:^|\/)\.\.(?:\/|$)/.test(req.url.split("?")[0])
      ) {
        res.writeHead(400)
        res.end()
        return
      }
      const chunks = []
      let size = 0
      for await (const chunk of req) {
        size += chunk.length
        if (size > 655_360) {
          res.writeHead(413)
          res.end("WorkBuddy 本地账号代理请求过大，请减少本轮上下文")
          return
        }
        chunks.push(chunk)
      }
      if (controller.signal.aborted) return
      const headers = {}
      for (const key of ["content-type", "accept"])
        if (typeof req.headers[key] === "string")
          headers[key] = req.headers[key]
      const result = await broker.requestFetch(
        {
          method: req.method,
          path: url.pathname,
          headers,
          query: Object.fromEntries(url.searchParams),
          ...(size
            ? {
                body_b64: Buffer.concat(chunks).toString("base64"),
              }
            : {}),
        },
        controller.signal
      )
      if (controller.signal.aborted) return
      if (
        !Number.isInteger(result?.status) ||
        result.status < 200 ||
        result.status > 599 ||
        typeof result.body_b64 !== "string" ||
        !/^[A-Za-z0-9+/]*={0,2}$/.test(result.body_b64)
      )
        throw new Error("Invalid broker response")
      const body = Buffer.from(result.body_b64, "base64")
      if (
        body.length > 655_360 ||
        (result.status >= 300 && result.status < 400)
      )
        throw new Error("Invalid broker response")
      const responseHeaders = {}
      for (const key of [
        "content-type",
        "etag",
        "last-modified",
        "retry-after",
        "x-request-id",
      ]) {
        const value = result.headers?.[key]
        if (typeof value === "string" && !/[\r\n]/.test(value))
          responseHeaders[key] = value
      }
      res.writeHead(result.status, responseHeaders)
      res.end(body)
    } catch {
      if (!res.headersSent)
        res.writeHead(422, {
          "content-type": "application/json",
        })
      res.end(
        JSON.stringify({
          error: {
            type: "workbuddy_local_transport",
            code: "WORKBUDDY_LOCAL_REQUEST_FAILED",
            message:
              "WorkBuddy 本地账号代理请求失败或超过宿主限制，请检查宿主后手动重试",
          },
        })
      )
    } finally {
      active.delete(controller)
      res.removeListener("close", abort)
    }
  })
  server.requestTimeout = 60_000
  server.headersTimeout = 10_000
  server.maxConnections = 16
  server.on("connection", (socket) => {
    sockets.add(socket)
    socket.on("close", () => sockets.delete(socket))
  })
  const dispose = () => {
    if (disposing) return disposing
    disposing = (async () => {
      for (const controller of active) controller.abort()
      broker?.dispose()
      for (const socket of sockets) socket.destroy()
      if (server.listening)
        await new Promise((resolve) => server.close(() => resolve()))
      if (proc && !exited) {
        proc.kill("SIGTERM")
        const wait = (ms) =>
          new Promise((resolve) => {
            const timer = setTimeout(() => resolve(false), ms)
            exit.then(() => {
              clearTimeout(timer)
              resolve(true)
            })
          })
        if (!(await wait(5000))) {
          proc.kill("SIGKILL")
          if (!(await wait(5000)))
            throw new Error(
              "WorkBuddy own worker cleanup could not be confirmed"
            )
        }
      }
      nonceBytes.fill(0)
    })()
    void disposing.catch(() => {
      disposing = undefined
    })
    return disposing
  }
  const abort = () => {
    rejectEndpoint?.(cancelled())
    if (proc && !exited) proc.kill("SIGTERM")
  }
  signal?.addEventListener("abort", abort, {
    once: true,
  })
  try {
    const runtime = installedRuntime(scriptPath)
    const connect = () =>
      connectWorkbuddyBroker(configDir, signal, (error) => {
        connectionError = error
        rejectEndpoint?.(error)
        if (proc && !exited) proc.kill("SIGTERM")
      })
    broker =
      process.platform === "win32"
        ? await connectOrStartDesktop(
            connect,
            () => launchDesktop(runtime),
            signal
          )
        : await connect()
    if (signal?.aborted) throw cancelled()
    if (connectionError) throw connectionError
    const productPath = path.join(
      path.dirname(fs.realpathSync(scriptPath)),
      "..",
      "product.json"
    )
    const modelConfig = await loadWorkbuddyModelConfig(
      broker,
      JSON.parse(fs.readFileSync(productPath, "utf8")),
      signal
    )
    if (signal?.aborted) throw cancelled()
    if (connectionError) throw connectionError
    fs.mkdirSync(runtimeDir, {
      recursive: true,
      mode: 0o700,
    })
    ownedDirectory(runtimeDir)
    const workerDir = path.join(
      runtimeDir,
      createHash("sha256").update(fs.realpathSync(cwd)).digest("hex")
    )
    ownedDirectory(workerDir, true)
    await new Promise((resolve, reject) => {
      server.once("error", reject)
      server.listen(0, "127.0.0.1", resolve)
    })
    const origin = `http://127.0.0.1:${server.address().port}`
    const env = {
      ...process.env,
    }
    for (const key of Object.keys(env))
      if (
        /^(?:CODEBUDDY_|WORKBUDDY_|ACC_PRODUCT_CONFIG|ACC_USER_|ANTHROPIC_|OPENAI_)/.test(
          key
        )
      )
        delete env[key]
    Object.assign(env, {
      ELECTRON_RUN_AS_NODE: "1",
      CODEBUDDY_FORCE_LITE_WB_BUNDLE: "1",
      CODEBUDDY_CONFIG_DIR: workerDir,
      WORKBUDDY_CONFIG_DIR: workerDir,
      CODEBUDDY_AUTH_TOKEN: nonce,
      CODEBUDDY_BASE_URL: `${origin}/v2`,
      CODEBUDDY_INTERNET_ENVIRONMENT: "external",
      CODEBUDDY_CREDENTIALS_IN_MEMORY: "1",
      CODEBUDDY_DISABLE_LOCAL_STORAGE: "1",
      CODEBUDDY_DISABLE_PRODUCT_CACHE: "1",
      CODEBUDDY_DISABLE_CUSTOM_MODELS_FILE: "1",
      CODEBUDDY_API_KEY_DISABLED: "1",
      CODEBUDDY_API_KEY_HELPER_DISABLED: "1",
      CODEBUDDY_MAX_RETRIES: "0",
      CODEBUDDY_RETRY_WATCHDOG: "0",
      CODEBUDDY_GATEWAY_AUTH: "password",
      CODEBUDDY_GATEWAY_PASSWORD: gatewayPassword,
      CODEBUDDY_GATEWAY_DISABLE_API_DOCS: "1",
      SERVER__PORT: "0",
      SERVER__HOST: "127.0.0.1",
      DISABLE_AUTOUPDATER: "1",
      DISABLE_TELEMETRY: "1",
      ACC_PRODUCT_CONFIG_V3: JSON.stringify({
        ...modelConfig,
        endpoint: origin,
        networkEnvironment: "external",
        authentication: {
          type: "custom-token",
          attributes: {
            tokenType: "bearerToken",
            token: nonce,
          },
        },
      }),
    })
    env.CODEBUDDY_SESSION_SKILL_DIRS = [
      path.join(configDir, "skills"),
      path.join(configDir, "connectors", "skills"),
    ]
      .filter((dir) => {
        try {
          return fs.lstatSync(dir).isDirectory()
        } catch {
          return false
        }
      })
      .join(path.delimiter)
    if (signal?.aborted) throw cancelled()
    if (connectionError) throw connectionError
    const endpoint = new Promise((resolve, reject) => {
      rejectEndpoint = reject
      const timer = setTimeout(
        () => reject(new Error("WorkBuddy 内置 CLI 启动超时；未发送用户消息")),
        30_000
      )
      let buffer = "",
        announced = false
      const workerArgs = workbuddyNativeArgs(scriptPath, args, runtime?.script)
      proc = spawn(
        runtime?.command ?? command,
        [
          ...workerArgs,
          "--port",
          "0",
          "--host",
          "127.0.0.1",
          "--setting-sources",
          "none",
        ],
        {
          cwd,
          env,
          shell: false,
          windowsHide: true,
          stdio: ["ignore", "pipe", "pipe"],
        }
      )
      exit = new Promise((done) =>
        proc.once("close", () => {
          exited = true
          done()
        })
      )
      proc.once("error", () =>
        reject(new Error("WorkBuddy 内置 CLI 无法启动，请检查安装完整性"))
      )
      proc.once("close", () =>
        reject(new Error("WorkBuddy 内置 CLI 在就绪前退出"))
      )
      proc.stdout.on("data", (chunk) => {
        if (announced) return
        buffer += chunk.toString("utf8")
        if (buffer.length > 65_536) {
          reject(new Error("WorkBuddy 启动公告过大"))
          return
        }
        let newline
        while ((newline = buffer.indexOf("\n")) >= 0) {
          const line = buffer.slice(0, newline).replace(/\x1b\[[0-9;]*m/g, "")
          buffer = buffer.slice(newline + 1)
          const match =
            /^\s*Endpoint\s+(http:\/\/127\.0\.0\.1:(\d+))\/?\s*$/.exec(line)
          if (match && Number(match[2]) > 0 && Number(match[2]) <= 65535) {
            announced = true
            buffer = ""
            clearTimeout(timer)
            resolve(match[1])
            return
          }
        }
      })
      proc.stderr.on("data", () => {})
      const clear = () => clearTimeout(timer)
      proc.once("close", clear)
      proc.once("error", clear)
      signal?.addEventListener("abort", clear, {
        once: true,
      })
      void exit.then(() => signal?.removeEventListener("abort", clear))
    })
    const result = await endpoint
    if (signal?.aborted) throw cancelled()
    if (connectionError) throw connectionError
    const killNow = () => {
      if (proc && !exited) {
        try {
          proc.kill("SIGTERM")
        } catch {}
      }
    }
    return {
      endpoint: result,
      authToken: gatewayPassword,
      dispose,
      killNow,
    }
  } catch (error) {
    try {
      await dispose()
    } catch {
      throw Object.assign(
        new Error("WorkBuddy own worker cleanup could not be confirmed"),
        {
          workbuddyCleanup: dispose,
        }
      )
    }
    throw error
  } finally {
    rejectEndpoint = undefined
    signal?.removeEventListener("abort", abort)
  }
}
