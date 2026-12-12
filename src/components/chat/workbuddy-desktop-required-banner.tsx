"use client"

import { useCallback, useState, useSyncExternalStore } from "react"
import { useTranslations } from "next-intl"
import { AlertCircle } from "lucide-react"
import { Button } from "@/components/ui/button"
import type { ConnectionStoreApi } from "@/contexts/acp-connections-context"
import { WORKBUDDY_DESKTOP_REQUIRED } from "@/lib/acp-error-presentation"
import { workbuddyLaunchDesktop } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { isDesktop, isRemoteDesktopMode } from "@/lib/transport"

export function useWorkBuddyDesktopRequired(
  store: ConnectionStoreApi | null,
  contextKey: string
) {
  const subscribe = useCallback(
    (callback: () => void) =>
      store?.subscribeKey(contextKey, callback) ?? (() => {}),
    [contextKey, store]
  )
  const getSnapshot = useCallback(
    () =>
      store?.getConnectError(contextKey)?.code === WORKBUDDY_DESKTOP_REQUIRED,
    [contextKey, store]
  )
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}

export function WorkBuddyDesktopRequiredBanner() {
  const t = useTranslations("AcpAgentSettings.workbuddy")
  const launchable = isDesktop() && !isRemoteDesktopMode()
  const [launching, setLaunching] = useState(false)
  const [status, setStatus] = useState<string | null>(null)

  async function handleLaunch() {
    setLaunching(true)
    setStatus(null)
    try {
      await workbuddyLaunchDesktop()
      setStatus(t("launchRequested"))
    } catch (error) {
      setStatus(t("launchFailed", { message: toErrorMessage(error) }))
    } finally {
      setLaunching(false)
    }
  }

  return (
    <div
      role="alert"
      className="flex w-full flex-wrap items-center gap-2 rounded-md border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs text-destructive"
    >
      <AlertCircle aria-hidden="true" className="size-4 shrink-0" />
      <span className="min-w-40 flex-1">
        {t(launchable ? "desktopRequired" : "desktopRequiredWeb")}
      </span>
      {launchable && (
        <Button
          type="button"
          variant="outline"
          size="xs"
          disabled={launching}
          aria-busy={launching}
          onClick={() => void handleLaunch()}
        >
          {t("launchDesktop")}
        </Button>
      )}
      {status && (
        <p role="status" className="basis-full">
          {status}
        </p>
      )}
    </div>
  )
}
