"use client"

import { AtSign, Settings2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { useRef, useState } from "react"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { groupChatSetMentionPolicy } from "@/lib/api"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import type {
  GroupChatMentionPolicy,
  GroupChatMentionPolicySnapshot,
  GroupChatMessagePage,
  GroupChatSetMentionPolicyRequest,
} from "@/lib/types"

const LIMITS = {
  maxMentionsPerPost: 5,
  maxMentionHops: 5,
  maxMemberTriggersPerRound: 12,
  maxMemberTriggersPerRun: 24,
} as const

type BudgetKey = keyof typeof LIMITS
const budgetKeys = Object.keys(LIMITS) as BudgetKey[]

export function useGroupChatMentionPolicy(
  roomId: string,
  cacheKey: string,
  page: GroupChatMessagePage | null,
  refresh: () => void
) {
  const t = useTranslations("GroupChat.memberMentions")
  const [saved, setSaved] = useState<{
    cacheKey: string
    snapshot: GroupChatMentionPolicySnapshot
  }>()
  const [busy, setBusy] = useState(false)
  const saving = useRef(false)
  const server = page?.mentionPolicy
  const snapshot =
    server &&
    saved?.cacheKey === cacheKey &&
    BigInt(saved.snapshot.stateRev) > BigInt(server.stateRev)
      ? saved.snapshot
      : server
  const available = Boolean(snapshot && page?.memberMentionsAvailable)

  async function save(
    change: Pick<GroupChatSetMentionPolicyRequest, "allowMemberMentions"> &
      Partial<GroupChatMentionPolicy>,
    expected: string
  ) {
    if (
      (!available &&
        (!snapshot?.policy.allowMemberMentions ||
          change.allowMemberMentions)) ||
      saving.current
    )
      return false
    saving.current = true
    setBusy(true)
    try {
      const updated = await groupChatSetMentionPolicy({
        roomId,
        expectedMentionPolicyRev: expected,
        ...change,
      })
      setSaved({ cacheKey, snapshot: updated })
      return true
    } catch (cause) {
      toast.error(
        extractAppCommandError(cause)?.code === "mention_policy_rev_conflict"
          ? t("conflict")
          : toErrorMessage(cause)
      )
      return false
    } finally {
      saving.current = false
      setBusy(false)
      refresh()
    }
  }

  return { snapshot, available, busy, ready: page !== null, save }
}

type PolicyControl = ReturnType<typeof useGroupChatMentionPolicy>

export function GroupChatMentionControls({
  control,
  disabled,
  openSettings,
}: {
  control: PolicyControl
  disabled: boolean
  openSettings: () => void
}) {
  const t = useTranslations("GroupChat.memberMentions")
  const { snapshot, available, busy, ready, save } = control
  const enabled = snapshot?.policy.allowMemberMentions ?? false
  const blocked = disabled || !available || busy
  return (
    <div className="flex flex-wrap items-center gap-1">
      <Button
        type="button"
        size="sm"
        variant={enabled ? "secondary" : "ghost"}
        role="switch"
        aria-checked={enabled}
        aria-label={t("label")}
        title={available ? t("label") : t("requiresTools")}
        disabled={disabled || busy || (!available && !enabled)}
        onClick={() => {
          if (snapshot)
            void save(
              { allowMemberMentions: !enabled },
              snapshot.mentionPolicyRev
            )
        }}
      >
        <AtSign />
        {t("label")}
      </Button>
      <Button
        type="button"
        size="icon-sm"
        variant="ghost"
        aria-label={t("settings")}
        title={available ? t("settings") : t("requiresTools")}
        disabled={blocked}
        onClick={openSettings}
      >
        <Settings2 />
      </Button>
      {enabled && snapshot && (
        <span className="text-xs text-muted-foreground">
          {t("rules", {
            hops: snapshot.policy.maxMentionHops,
            round: snapshot.policy.maxMemberTriggersPerRound,
          })}
        </span>
      )}
      {!available && ready && (
        <span className="text-xs text-muted-foreground">
          {t("requiresTools")}
        </span>
      )}
    </div>
  )
}

export function GroupChatMentionLimitsDialog({
  control,
  onClose,
}: {
  control: PolicyControl
  onClose: () => void
}) {
  const t = useTranslations("GroupChat.memberMentions")
  const common = useTranslations("Folder.common")
  const [initial] = useState(control.snapshot)
  const stale = initial?.mentionPolicyRev !== control.snapshot?.mentionPolicyRev
  if (!initial) return null
  return (
    <Dialog open onOpenChange={(open) => !open && !control.busy && onClose()}>
      <DialogContent className="sm:max-w-sm">
        <DialogHeader>
          <DialogTitle>{t("settings")}</DialogTitle>
          <DialogDescription>{t("limitsDescription")}</DialogDescription>
        </DialogHeader>
        <form
          className="space-y-3"
          onSubmit={async (event) => {
            event.preventDefault()
            const values = new FormData(event.currentTarget)
            const limits = Object.fromEntries(
              budgetKeys.map((key) => [key, Number(values.get(key))])
            )
            if (
              await control.save(
                {
                  ...limits,
                  allowMemberMentions: initial.policy.allowMemberMentions,
                },
                initial.mentionPolicyRev
              )
            )
              onClose()
          }}
        >
          <div className="grid grid-cols-2 gap-3">
            {budgetKeys.map((key) => (
              <label key={key} className="space-y-1 text-xs">
                <span>{t(key)}</span>
                <Input
                  name={key}
                  type="number"
                  min={1}
                  max={LIMITS[key]}
                  step={1}
                  required
                  disabled={control.busy}
                  defaultValue={initial.policy[key]}
                />
              </label>
            ))}
          </div>
          {stale && (
            <p role="alert" className="text-sm">
              {t("conflict")}
            </p>
          )}
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              onClick={onClose}
              disabled={control.busy}
            >
              {common("cancel")}
            </Button>
            <Button
              type="submit"
              disabled={stale || !control.available || control.busy}
            >
              {common("save")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
