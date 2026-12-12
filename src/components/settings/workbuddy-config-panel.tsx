"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { Switch } from "@/components/ui/switch"
import { acpSetWorkBuddyNoAutoLaunch } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"

export function WorkBuddyConfigPanel({
  noAutoLaunch,
  onSaved,
  onOpenCodeBuddy,
}: {
  noAutoLaunch: boolean
  onSaved: (enabled: boolean) => void
  onOpenCodeBuddy?: () => void
}) {
  const t = useTranslations("AcpAgentSettings.workbuddy")
  const [saving, setSaving] = useState(false)

  async function handleChange(enabled: boolean) {
    setSaving(true)
    try {
      const saved = await acpSetWorkBuddyNoAutoLaunch(enabled)
      onSaved(saved.enabled)
      if (saved.staleConnectionCount > 0) toast.info(t("existingConnections"))
    } catch (error) {
      toast.error(t("saveFailed", { message: toErrorMessage(error) }))
    } finally {
      setSaving(false)
    }
  }

  return (
    <div className="space-y-4 rounded-md border p-3 text-xs">
      <section className="space-y-2">
        <h3 className="font-medium">{t("desktopAccountTitle")}</h3>
        <p className="text-muted-foreground">
          {t("desktopAccountDescription")}
        </p>
        <label className="flex items-start gap-2">
          <Switch
            checked={noAutoLaunch}
            disabled={saving}
            aria-busy={saving}
            aria-label={t("noAutoLaunch")}
            onCheckedChange={(enabled) => void handleChange(enabled)}
          />
          <span>
            {t("noAutoLaunch")}
            <span className="block text-muted-foreground">
              {t("nextConnection")}
            </span>
          </span>
        </label>
      </section>
      <section className="space-y-2 border-t pt-3">
        <h3 className="font-medium">{t("cliTitle")}</h3>
        <p className="text-muted-foreground">{t("cliDescription")}</p>
        {onOpenCodeBuddy && (
          <Button
            type="button"
            size="xs"
            variant="outline"
            onClick={onOpenCodeBuddy}
          >
            {t("openCodeBuddySettings")}
          </Button>
        )}
      </section>
    </div>
  )
}
