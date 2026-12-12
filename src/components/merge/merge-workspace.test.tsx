import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { startTransition, useEffect, useLayoutEffect, useState } from "react"
import type { ComponentProps } from "react"
import { beforeEach, expect, it, onTestFinished, vi } from "vitest"
import { MergePage } from "@/i18n/messages/en.json"
import { MergeWorkspace } from "./merge-workspace"
import type { ThreePaneMergeEditor } from "./three-pane-merge-editor"

const { list, versions, resolve, abort, complete, pull, emit, pet, toast } =
  vi.hoisted(() => {
    const rpc = () => vi.fn(async () => {})
    return {
      list: vi.fn(async () => ["A", "B", "C"]),
      versions: vi.fn(async (_: string, name: string) => file(name)),
      resolve: rpc(),
      abort: rpc(),
      complete: rpc(),
      pull: rpc(),
      emit: rpc(),
      pet: rpc(),
      toast: { error: vi.fn(), success: vi.fn(), warning: vi.fn() },
    }
  })
vi.mock("@/lib/api", () => ({
  gitListConflicts: list,
  gitConflictFileVersions: versions,
  gitResolveConflict: resolve,
  gitAbortOperation: abort,
  gitContinueOperation: complete,
  gitStartPullMerge: pull,
}))
vi.mock("@tauri-apps/api/event", () => ({ emit }))
vi.mock("@/lib/pet/api", () => ({ petCelebrate: pet }))
vi.mock("sonner", () => ({ toast }))

type Editor = Required<ComponentProps<typeof ThreePaneMergeEditor>>
let editor: Editor
vi.mock("./three-pane-merge-editor", () => ({
  ThreePaneMergeEditor: function EditorStub(props: Editor) {
    const [initial] = useState(props.merged)
    useEffect(() => {
      editor = props
    }, [props])
    return <output data-initial={initial}>{props.merged}</output>
  },
}))

const path = "/repo"
const mark = "Mark Resolved"
const finish = "Complete Merge"
const aborted = "folder://merge-aborted"
const resolved = "folder://merge-conflict-resolved"
const folder = { folder_id: 1 }
const props = {
  folderId: 1,
  folderPath: path,
  operation: "merge",
  upstreamCommit: "old-tip",
  onCompleted: vi.fn(),
  onAborted: vi.fn(),
}
type Props = Partial<ComponentProps<typeof MergeWorkspace>>
const view = (overrides?: Props) => (
  <NextIntlClientProvider locale="en" messages={{ MergePage }} timeZone="UTC">
    <MergeWorkspace {...props} {...overrides} />
  </NextIntlClientProvider>
)

const button = (name: string) => screen.getByRole("button", { name })
const findButton = (name: string) => screen.queryByRole("button", { name })
const click = (name: string) => fireEvent.click(button(name))
const flush = () => act(() => vi.dynamicImportSettled())
async function press(name: string) {
  click(name)
  await flush()
}
type Rpc<T> = { mockReturnValueOnce(value: Promise<T>): unknown }
function deferred<T>(rpc: Rpc<T>) {
  let resolve!: (value: T) => void
  let reject!: (reason: Error) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  rpc.mockReturnValueOnce(promise)
  return { promise, resolve, reject }
}
async function mount(overrides?: Props, reactStrictMode = false) {
  const screenView = render(view(overrides), { reactStrictMode })
  await flush()
  return screenView
}
const file = (merged: string) => ({
  base: "base",
  ours: "ours",
  theirs: "theirs",
  merged,
})
const report = (content: string) =>
  act(() => {
    editor.onContentChange(content)
    editor.onConflictStatusChange(false)
  })

beforeEach(() => void vi.resetAllMocks())

it.each([false, true])("1 protects B (read failed: %s)", async (failed) => {
  await mount()
  report("A edit")
  const read = deferred(versions)
  click("B")
  if (failed) await act(async () => read.reject(new Error("B unreadable")))
  expect(button("Abort")).toBeEnabled()
  expect.soft(button(mark)).toBeDisabled()
  click(mark)
  expect.soft(resolve).not.toHaveBeenCalled()
  expect(versions).toHaveBeenLastCalledWith(path, "B")
  if (failed) expect(toast.error).toHaveBeenCalledWith("B unreadable")
})

const arrivals = ["early", "late", "reject"]
it.each(arrivals)("2 keeps B current when A is %s", async (order) => {
  const a = deferred(versions)
  const b = deferred(versions)
  await mount()
  click("B")
  if (order === "early") {
    await act(async () => a.resolve(file("old A")))
    expect.soft(screen.queryByText(MergePage.loadingFile)).toBeInTheDocument()
  }
  await act(async () => b.resolve(file("current B")))
  await act(async () => {
    if (order === "late") a.resolve(file("old A"))
    if (order === "reject") a.reject(new Error("stale A"))
  })
  expect.soft(screen.queryByText("current B")).toBeInTheDocument()
  expect.soft(toast.error).not.toHaveBeenCalled()
  expect(versions.mock.calls).toEqual([
    [path, "A"],
    [path, "B"],
  ])
})

it("3 requires fresh reports and accepts an empty result", async () => {
  await mount()
  const old = editor
  report("A1 edit")
  versions.mockResolvedValueOnce(file("A2"))
  await act(async () => click("A"))
  expect.soft(screen.queryByText("A2")).toHaveAttribute("data-initial", "A2")
  expect.soft(button(mark)).toBeDisabled()
  act(() => {
    editor.onConflictStatusChange(true)
    old.onContentChange("stale text")
  })
  expect.soft(button(mark)).toBeDisabled()
  act(() => {
    editor.onContentChange("")
    old.onConflictStatusChange(false)
  })
  expect.soft(button(mark)).toBeEnabled()
  click(mark)
  expect.soft(toast.warning).toHaveBeenCalledWith(MergePage.unresolvedConflicts)
  expect.soft(resolve).not.toHaveBeenCalled()
  act(() => editor.onConflictStatusChange(false))
  act(() => old.onContentChange("stale text"))
  await press(mark)
  expect(resolve).toHaveBeenCalledExactlyOnceWith(path, "A", "")
})

it.each([false, true])("4 advances (browse: %s)", async (browse) => {
  const notice = deferred(emit)
  await mount({}, true)
  versions.mockClear()
  report("A merged")
  if (browse) resolve.mockImplementationOnce(async () => void click(mark))
  await press(mark)
  expect.soft(resolve).toHaveBeenCalledExactlyOnceWith(path, "A", "A merged")
  expect.soft(emit).toHaveBeenCalledWith(resolved, { ...folder, file: "A" })
  expect(button("C")).toBeEnabled()
  if (browse) click("C")
  await act(async () => notice.resolve())
  expect(versions.mock.calls).toEqual([[path, browse ? "C" : "B"]])
})

it.each<Props>([
  { folderPath: "/other" },
  { folderId: 2 },
  { operation: "rebase" },
  { upstreamCommit: "new-tip" },
])("5 drops the old list when scope changes by %o", async (change) => {
  const old = deferred(list)
  list.mockResolvedValue(["fresh"])
  const screenView = await mount()
  await act(async () => screenView.rerender(view(change)))
  await act(async () => old.resolve(["stale"]))
  const newPath = change.folderPath ?? path
  expect.soft(list.mock.calls).toEqual([[path], [newPath]])
  expect.soft(findButton("stale")).not.toBeInTheDocument()
  expect(versions).toHaveBeenCalledExactlyOnceWith(newPath, "fresh")
})

it.each([mark, "Abort"])("5 waits for %s on the same path", async (label) => {
  const write = deferred(label === mark ? resolve : abort)
  const { rerender } = await mount()
  if (label === mark) report("A edit")
  click(label)
  await act(async () => rerender(view({ folderId: 2 })))
  expect.soft(list).toHaveBeenCalledTimes(1)
  expect.soft(button("Abort")).toBeDisabled()
  await act(async () => rerender(view({ folderId: 3, operation: "pull" })))
  expect.soft(pull).not.toHaveBeenCalled()
  await act(async () => write.resolve())
  await flush()
  expect.soft(pull).toHaveBeenCalledExactlyOnceWith(path, "old-tip")
  expect.soft(list.mock.calls).toEqual([[path], [path]])
  expect.soft(emit).not.toHaveBeenCalled()
  expect(button("A")).toBeEnabled()
})

it.each(["prepare", "list", "empty"])("6 pull %s", async (outcome) => {
  const write = deferred(pull)
  list.mockResolvedValue([])
  if (outcome === "list") list.mockRejectedValue(new Error("list failed"))
  const screenView = await mount({ operation: "pull" }, true)
  expect.soft(button("Abort")).toBeDisabled()
  click("Abort")
  expect.soft(abort).not.toHaveBeenCalled()
  screenView.rerender(view({ operation: "pull", onAborted: vi.fn() }))
  expect.soft(pull).toHaveBeenCalledExactlyOnceWith(path, "old-tip")
  expect(list).not.toHaveBeenCalled()
  const failure = outcome === "prepare" && new Error("prepare failed")
  await act(async () => (failure ? write.reject(failure) : write.resolve()))
  expect.soft(list.mock.calls).toEqual(outcome === "prepare" ? [] : [[path]])
  const errors = outcome === "empty" ? [] : [[`${outcome} failed`]]
  expect.soft(toast.error.mock.calls).toEqual(errors)
  expect(findButton(finish)).not.toBeInTheDocument()
  expect(button("Abort")).toBeEnabled()
  await press("Abort")
  expect(abort).toHaveBeenLastCalledWith(path, "pull")
})

it.each(["Abort", finish])("7 locks successful %s", async (label) => {
  const isComplete = label === finish
  const rpc = isComplete ? complete : abort
  const latest = vi.fn()
  list.mockResolvedValue(["A"])
  const screenView = await mount()
  if (isComplete) {
    const resolving = deferred(emit)
    report("final")
    await press(mark)
    expect.soft(button(finish)).toBeDisabled()
    click(finish)
    expect.soft(complete).not.toHaveBeenCalled()
    await act(async () => resolving.resolve())
  }
  const notice = deferred(emit.mockClear())
  await press(label)
  expect.soft(button(label)).toBeDisabled()
  const event = isComplete ? "folder://merge-completed" : aborted
  expect.soft(emit).toHaveBeenCalledWith(event, folder)
  expect(toast.success).toHaveBeenCalledBefore(emit)
  const callback = isComplete ? "onCompleted" : "onAborted"
  screenView.rerender(view({ [callback]: latest }))
  await act(async () => notice.resolve())
  expect.soft(button(label)).toBeDisabled()
  click(label)
  expect.soft(rpc).toHaveBeenCalledExactlyOnceWith(path, "merge")
  expect.soft(pet).toHaveBeenCalledWith(isComplete ? "jumping" : "failed")
  expect.soft(latest).toHaveBeenCalledOnce()
  expect.soft(pet).toHaveBeenCalledBefore(latest)
  expect(list).toHaveBeenCalledExactlyOnceWith(path)
})

const departures = ["rpc", "import", "event", "same-path switch", "unmount"]
it.each(departures)("5/7 drops old Abort work after %s", async (stage) => {
  const switching = stage === "same-path switch"
  const atCommit = switching || stage === "unmount"
  const read = stage === "event" ? deferred(versions) : undefined
  const pending = deferred(atCommit || stage === "rpc" ? abort : emit)
  const passiveCleanup = vi.fn()

  function Host({ leave = false, folderPath = path }) {
    const [left, setLeft] = useState(false)
    useLayoutEffect(() => {
      if (left) pending.resolve()
      else if (leave) queueMicrotask(() => startTransition(() => setLeft(true)))
    }, [left, leave])
    useEffect(() => (left ? undefined : passiveCleanup), [left])
    if (stage === "unmount" && left) return null
    return view(left ? { folderId: 2, operation: "pull" } : { folderPath })
  }

  if (atCommit) await import("@tauri-apps/api/event")
  const { unmount, rerender } = render(<Host />)
  await flush()
  if (stage === "import")
    toast.success.mockImplementationOnce(() => queueMicrotask(unmount))
  await press("Abort")
  if (stage === "rpc") rerender(<Host folderPath="/other" />)
  if (read) unmount()
  if (atCommit) {
    expect(abort).toHaveBeenCalledExactlyOnceWith(path, "merge")
    // Let React commit the transition without act flushing passive effects.
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", false)
    onTestFinished(() => void vi.unstubAllGlobals())
    rerender(<Host leave />)
    await pending.promise
    expect(passiveCleanup).not.toHaveBeenCalled()
    await waitFor(() => expect(passiveCleanup).toHaveBeenCalledOnce())
    expect.soft(toast.success).not.toHaveBeenCalled()
  } else {
    await act(async () => {
      pending.resolve()
      read?.reject(new Error("unmounted"))
    })
  }
  await flush()
  expect.soft(emit.mock.calls).toEqual(read ? [[aborted, folder]] : [])
  for (const effect of [props.onAborted, toast.error, pet])
    expect.soft(effect).not.toHaveBeenCalled()
  if (switching) {
    expect.soft(pull).toHaveBeenCalledExactlyOnceWith(path, "old-tip")
    expect.soft(list.mock.calls).toEqual([[path], [path]])
  }
})
