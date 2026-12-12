"use client"

import { useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { GitFork } from "lucide-react"
import { Button } from "@/components/ui/button"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import {
  getDelegationSettings,
  setDelegationSettings,
  type DelegationParallelPolicy,
  type DelegationSettings,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { subscribe } from "@/lib/platform"
import { DELEGATION_SETTINGS_CHANGED_EVENT } from "@/lib/types"

export function DelegationParallelControl({
  showLabel = false,
  singleOutput = false,
  onChooseWorkspace,
  openWorktreeRef,
}: {
  showLabel?: boolean
  singleOutput?: boolean
  onChooseWorkspace?: () => void
  openWorktreeRef?: React.RefObject<(() => void) | null>
}) {
  const t = useTranslations("DelegationParallel")
  const tBranch = useTranslations("Folder.branchDropdown")
  const [open, setOpen] = useState(false)
  const [hasWorktree, setHasWorktree] = useState(false)
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        if (next) setHasWorktree(Boolean(openWorktreeRef?.current))
        setOpen(next)
      }}
    >
      <PopoverTrigger asChild>
        <Button
          type="button"
          size={showLabel ? "sm" : "icon-sm"}
          variant="ghost"
          title={t("title")}
          aria-label={t("title")}
        >
          <GitFork />
          {showLabel && t("title")}
        </Button>
      </PopoverTrigger>
      {open && (
        <PopoverContent className="w-72 space-y-3 text-sm" align="start">
          <ParallelSettings
            singleOutput={singleOutput}
            workspaceLabel={
              hasWorktree
                ? tBranch("dialogs.newWorktreeTitle")
                : t("chooseWorkspace")
            }
            onChooseWorkspace={
              hasWorktree || onChooseWorkspace
                ? () => {
                    setOpen(false)
                    if (hasWorktree) openWorktreeRef?.current?.()
                    else onChooseWorkspace?.()
                  }
                : undefined
            }
            onWait={() => setOpen(false)}
          />
        </PopoverContent>
      )}
    </Popover>
  )
}

function ParallelSettings({
  singleOutput,
  workspaceLabel,
  onChooseWorkspace,
  onWait,
}: {
  singleOutput: boolean
  workspaceLabel: string
  onChooseWorkspace?: () => void
  onWait: () => void
}) {
  const t = useTranslations("DelegationParallel")
  const [settings, setSettings] = useState<DelegationSettings | null>(null)
  const [error, setError] = useState("")
  const [saving, setSaving] = useState(false)
  const revision = useRef(0)
  useEffect(() => {
    let closed = false
    let release: (() => void) | undefined
    const apply = (value: DelegationSettings) => {
      if (!closed) {
        setSettings(value)
        setError("")
      }
    }
    void (async () => {
      release = await subscribe<DelegationSettings>(
        DELEGATION_SETTINGS_CHANGED_EVENT,
        (value) => {
          revision.current++
          apply(value)
        }
      ).catch(() => undefined)
      if (closed) {
        release?.()
        return
      }
      const generation = revision.current
      const value = await getDelegationSettings()
      if (revision.current === generation) apply(value)
    })().catch((cause) => {
      if (!closed) setError(toErrorMessage(cause))
    })
    return () => {
      closed = true
      release?.()
    }
  }, [])
  async function save(
    patch: Pick<DelegationSettings, "parallelPolicy" | "parallelModeEnabled">
  ) {
    if (!settings || saving) return
    const generation = revision.current
    setSaving(true)
    setError("")
    try {
      const updated = await setDelegationSettings(patch)
      if (generation === revision.current) setSettings(updated)
    } catch (cause) {
      setError(toErrorMessage(cause))
    } finally {
      setSaving(false)
    }
  }
  const policy = settings?.parallelPolicy
  const supported =
    settings?.parallelModeEnabled !== undefined && policy !== undefined
  const serial =
    singleOutput ||
    !settings?.parallelModeEnabled ||
    policy?.mode === "serial" ||
    policy?.maxParallel === 1
  const disabled = saving || !settings?.enabled || !supported
  const serialReason = !settings?.parallelModeEnabled
    ? "parallel_rollout_disabled"
    : policy?.maxParallel === 1
      ? "max_parallel_is_one"
      : null
  return (
    <>
      <p className="font-medium">{t("defaults")}</p>
      {error && (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      )}
      {settings && (
        <>
          {supported && policy && (
            <fieldset
              disabled={disabled}
              className="space-y-2 disabled:opacity-60"
            >
              <label className="flex items-center justify-between gap-2">
                {t("mode")}
                <select
                  className="rounded border bg-background p-1"
                  value={policy.mode}
                  onChange={(e) =>
                    void save({
                      parallelPolicy: {
                        ...policy,
                        mode: e.target
                          .value as DelegationParallelPolicy["mode"],
                      },
                    })
                  }
                >
                  {(["auto", "serial", "parallel"] as const).map((mode) => (
                    <option key={mode} value={mode}>
                      {t(mode)}
                    </option>
                  ))}
                </select>
              </label>
              <label className="flex items-center justify-between gap-2">
                {t("limit")}
                <select
                  className="rounded border bg-background p-1"
                  value={policy.maxParallel}
                  onChange={(e) =>
                    void save({
                      parallelPolicy: {
                        ...policy,
                        maxParallel: Number(e.target.value),
                      },
                    })
                  }
                >
                  {Array.from({ length: 8 }, (_, index) => index + 1).map(
                    (n) => (
                      <option key={n}>{n}</option>
                    )
                  )}
                </select>
              </label>
              <label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={policy.allowSameAgent}
                  onChange={(e) =>
                    void save({
                      parallelPolicy: {
                        ...policy,
                        allowSameAgent: e.target.checked,
                      },
                    })
                  }
                />
                {t("sameAgent")}
              </label>
              <label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={!settings.parallelModeEnabled}
                  onChange={(e) =>
                    void save({ parallelModeEnabled: !e.target.checked })
                  }
                />
                {t("conservative")}
              </label>
            </fieldset>
          )}
          <div className="space-y-2 rounded-md border bg-muted/30 p-2 text-xs">
            <p role="status">
              {t(
                !settings.enabled
                  ? "disabled"
                  : !supported
                    ? "unsupported"
                    : serial
                      ? "single"
                      : "multi"
              )}
            </p>
            {(!settings.enabled || !supported || serial) && (
              <>
                {settings.enabled && supported && serialReason && (
                  <p>{t(`reason.${serialReason}`)}</p>
                )}
                <p>{t("waitHint")}</p>
                <Button
                  type="button"
                  size="xs"
                  variant="outline"
                  onClick={onWait}
                >
                  {t("wait")}
                </Button>
                {onChooseWorkspace && (
                  <Button
                    type="button"
                    size="xs"
                    variant="ghost"
                    onClick={onChooseWorkspace}
                  >
                    {workspaceLabel}
                  </Button>
                )}
              </>
            )}
          </div>
        </>
      )}
    </>
  )
}
