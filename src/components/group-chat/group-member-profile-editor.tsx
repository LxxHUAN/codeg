import { ChevronDown } from "lucide-react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Textarea } from "@/components/ui/textarea"
import type { GroupMemberSpec } from "@/lib/types"

export type MemberProfileDraft = {
  strengths?: string | string[]
  persona?: string
}

export function applyMemberProfileDraft(
  member: GroupMemberSpec,
  draft: MemberProfileDraft | undefined
): GroupMemberSpec {
  if (!draft) return member
  const { strengths, persona } = draft
  return {
    ...member,
    ...(strengths === undefined
      ? {}
      : {
          strengths:
            typeof strengths === "string"
              ? strengths
                  .split(/[,，、\n]/)
                  .map((s) => s.trim())
                  .filter(Boolean)
              : [...strengths],
        }),
    ...(persona === undefined ? {} : { persona: persona.trim() || null }),
  }
}

export function GroupMemberProfileEditor({
  member,
  isLead,
  draft,
  disabled,
  onChange,
  onReset,
}: {
  member: GroupMemberSpec
  isLead: boolean
  draft: MemberProfileDraft | undefined
  disabled: boolean
  onChange: (draft: MemberProfileDraft) => void
  onReset: () => void
}) {
  const t = useTranslations("GroupChat")
  const strengths = draft?.strengths ?? member.strengths
  return (
    <details className="group rounded-md border bg-background">
      <summary className="flex cursor-pointer list-none items-start justify-between gap-2 rounded-md p-2 text-sm focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none [&::-webkit-details-marker]:hidden">
        <span className="min-w-0 space-y-0.5">
          <span className="block break-words font-medium">{member.name}</span>
          <span className="block break-words text-xs text-muted-foreground">
            {t(isLead ? "host" : "member")}
          </span>
        </span>
        <ChevronDown
          aria-hidden="true"
          className="size-4 shrink-0 text-muted-foreground group-open:rotate-180"
        />
      </summary>
      <div className="space-y-2 border-t p-2">
        <p className="break-words text-xs text-muted-foreground">
          {member.role} · {member.agentType}
        </p>
        <label className="block space-y-1 text-xs">
          <span>{t("strengths")}</span>
          <Input
            value={
              typeof strengths === "string" ? strengths : strengths.join("、")
            }
            onChange={(event) => onChange({ strengths: event.target.value })}
            disabled={disabled}
          />
        </label>
        <label className="block space-y-1 text-xs">
          <span>{t("persona")}</span>
          <Textarea
            rows={2}
            className="field-sizing-fixed"
            value={draft?.persona ?? member.persona ?? ""}
            onChange={(event) => onChange({ persona: event.target.value })}
            disabled={disabled}
          />
        </label>
        {member.promptMd?.trim() && (
          <details className="text-xs">
            <summary className="cursor-pointer text-muted-foreground">
              {t("roleCard")}
            </summary>
            <p className="mt-1 max-h-48 overflow-auto whitespace-pre-wrap break-words">
              {member.promptMd}
            </p>
          </details>
        )}
        <Button
          type="button"
          variant="ghost"
          size="xs"
          disabled={disabled}
          onClick={onReset}
        >
          {t("restoreDefaults")}
        </Button>
      </div>
    </details>
  )
}
