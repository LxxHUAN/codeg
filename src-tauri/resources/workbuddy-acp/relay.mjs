import { createInterface } from "node:readline"

const MAX_MESSAGE_LENGTH = 4 * 1024 * 1024

export class WorkBuddyStartupError extends Error {
  constructor(message, acpCode = -32603, data) {
    super(message)
    this.acpCode = acpCode
    this.data = data
  }
}

export async function runAcpRelay(input, output, openConnection) {
  const lines = createInterface({ input, crlfDelay: Infinity })
  const startup = new AbortController()
  let connection
  let closed = false

  function publish(message) {
    if (!closed && !output.destroyed) {
      output.write(JSON.stringify(message) + "\n")
    }
  }

  function disconnect() {
    closed = true
    startup.abort()
    lines.close()
  }

  function replyError(id, error) {
    const startupError = error instanceof WorkBuddyStartupError
    const code = startupError ? error.acpCode : -32603
    const message = startupError
      ? error.message
      : "WorkBuddy 的本地会话连接失败。"
    publish({
      jsonrpc: "2.0",
      id,
      error: { code, message, data: startupError ? error.data : undefined },
    })
  }

  input.once("end", disconnect)
  input.once("close", disconnect)
  input.once("error", disconnect)
  output.once("error", disconnect)
  try {
    for await (const line of lines) {
      let request
      try {
        if (line.length > MAX_MESSAGE_LENGTH)
          throw new Error("ACP message too large")
        request = JSON.parse(line)
        if (!request || request.jsonrpc !== "2.0" || Array.isArray(request)) {
          throw new Error("Invalid JSON-RPC message")
        }
      } catch {
        publish({
          jsonrpc: "2.0",
          id: null,
          error: { code: -32700, message: "Invalid ACP message" },
        })
        continue
      }

      if (!connection) {
        try {
          connection = await openConnection(publish, disconnect, startup.signal)
        } catch (error) {
          if (
            typeof request.id === "number" ||
            typeof request.id === "string"
          ) {
            replyError(request.id, error)
          }
          break
        }
      }

      if (closed) break
      // A cancellation must be able to reach the worker during a prompt.
      void Promise.resolve(connection.send(request)).catch((error) => {
        if (typeof request.id === "number" || typeof request.id === "string") {
          replyError(request.id, error)
        }
      })
    }
  } finally {
    input.off("end", disconnect)
    input.off("close", disconnect)
    input.off("error", disconnect)
    output.off("error", disconnect)
    disconnect()
    input.pause()
    await connection?.dispose()
  }
}
