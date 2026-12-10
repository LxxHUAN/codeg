"use client"

import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type RefObject,
} from "react"
import { useTranslations } from "next-intl"
import { AtSign, X } from "lucide-react"
import { referenceToMarkdown } from "@/components/chat/composer/reference-text"
import { DelegationParallelControl } from "@/components/chat/composer/delegation-parallel-control"
import { resolveEffectiveSinglePolicy } from "@/lib/group-chat-prompt"
import { fileToSuggestion } from "@/components/chat/composer/suggestion/adapters"
import type { MentionRenderState } from "@/components/chat/composer/suggestion/mention-suggestion"
import {
  MENTION_HEADER_LISTBOX_ID,
  MENTION_LISTBOX_ID,
  SuggestionPopup,
} from "@/components/chat/composer/suggestion/suggestion-popup"
import type {
  ReferenceSearch,
  SuggestionPopupHandle,
} from "@/components/chat/composer/suggestion/types"
import type { ReferenceKind } from "@/components/chat/composer/types"
import { Button } from "@/components/ui/button"
import { useImeGuard } from "@/hooks/use-ime-guard"
import { searchWorkspaceFiles } from "@/lib/api"
import { getAgentLabel } from "@/lib/custom-agents"
import { canStartMentionAt } from "@/lib/mention-prefix"
import {
  loadGroupChatDraft,
  type GroupChatDraft,
} from "@/lib/message-input-draft"
import type { GroupChatRoom, GroupMemberSpec } from "@/lib/types"

const FILE_TABS = ["file"] as const satisfies readonly ReferenceKind[]
const NO_TABS: readonly ReferenceKind[] = []
const MAX_FILES = 20

type Mention = MentionRenderState & { scope: string }

function readMention(
  input: HTMLTextAreaElement,
  scope: string
): Mention | null {
  const { value, selectionStart: to, selectionEnd } = input
  if (to === 0 || to !== selectionEnd) return null
  const from = value.lastIndexOf("@", to - 1)
  if (from < 0 || !canStartMentionAt(value, from)) return null
  const query = value.slice(from + 1, to)
  if (/\s/u.test(query)) return null
  return { scope, query, range: { from, to }, getClientRect: null }
}

function sameMention(left: Mention | null, right: Mention | null): boolean {
  return (
    left === right ||
    (left !== null &&
      right !== null &&
      left.scope === right.scope &&
      left.query === right.query &&
      left.range.from === right.range.from &&
      left.range.to === right.range.to)
  )
}

function memberDetail(member: GroupMemberSpec): string {
  return [member.role, getAgentLabel(member.agentType)]
    .filter(Boolean)
    .join(" · ")
}

export function GroupChatComposer({
  room,
  ref,
  draftKey,
  selectedMemberIds,
  ambiguous,
  disabled,
  preparing,
  blind,
  onBlindChange,
  canContinue,
  onChooseWorkspace,
  onDraftChange,
  send,
}: {
  room: GroupChatRoom
  ref: RefObject<HTMLTextAreaElement | null>
  draftKey: string
  selectedMemberIds: string[]
  ambiguous: boolean
  disabled: boolean
  preparing: boolean
  blind: boolean
  onBlindChange: (checked: boolean) => void
  canContinue: boolean
  onChooseWorkspace?: () => void
  onDraftChange: (draft: GroupChatDraft) => void
  send: (draft: GroupChatDraft, continueRound: boolean) => Promise<void>
}) {
  const t = useTranslations()
  const ime = useImeGuard()
  const responseHintId = useId()
  const removedHintId = useId()
  const ambiguousHintId = useId()
  const blindHintId = useId()
  const popup = useRef<SuggestionPopupHandle>(null)
  const dismissed = useRef<Mention | null>(null)
  const [mention, setMention] = useState<Mention | null>(null)
  const [activeOption, setActiveOption] = useState<string | null>(null)
  const workspacePath =
    room.folderId != null ? room.workspacePath?.trim() || null : null
  const scope = `${room.id}\n${room.bindingRev ?? "0"}\n${workspacePath ?? ""}`
  const fileLabel = t("GroupChat.mentionFiles")
  const trigger = !disabled && mention?.scope === scope ? mention : null
  const membersById = useMemo(
    () => new Map(room.members.map((member) => [member.id, member])),
    [room.members]
  )
  const detailById = useMemo(() => {
    const counts = new Map<string, number>()
    const details = room.members.map((member) => {
      const detail = memberDetail(member)
      const key = JSON.stringify([member.name, detail])
      counts.set(key, (counts.get(key) ?? 0) + 1)
      return { id: member.id, key, detail }
    })
    return new Map(
      details.map(({ id, key, detail }) => {
        if (counts.get(key) === 1) return [id, detail]
        return [id, detail ? `${detail} · ${id}` : id]
      })
    )
  }, [room.members])
  const hasRemovedMember = selectedMemberIds.some((id) => !membersById.has(id))

  useEffect(() => {
    if (ref.current)
      ref.current.value = loadGroupChatDraft(draftKey)?.text ?? ""
  }, [draftKey, ref])

  const search = useCallback<ReferenceSearch>(
    async (query, signal) => {
      if (!workspacePath) return []
      const files = await searchWorkspaceFiles(workspacePath, query, {
        limit: MAX_FILES + 1,
        signal,
      })
      return [
        {
          kind: "file",
          label: fileLabel,
          items: files
            .slice(0, MAX_FILES)
            .map((file) =>
              fileToSuggestion(
                { name: file.name, relativePath: file.path, kind: file.kind },
                workspacePath
              )
            ),
          truncated: files.length > MAX_FILES,
        },
      ]
    },
    [workspacePath, fileLabel]
  )

  function syncMention(input: HTMLTextAreaElement) {
    if (disabled || ime.isComposing({ key: "" })) return
    const next = readMention(input, scope)
    if (dismissed.current && sameMention(dismissed.current, next)) return
    dismissed.current = null
    setMention((previous) => (sameMention(previous, next) ? previous : next))
  }

  function closeMention() {
    dismissed.current = ref.current ? readMention(ref.current, scope) : null
    setMention(null)
    setActiveOption(null)
  }

  function openMention() {
    const input = ref.current
    if (!input || disabled || ime.isComposing({ key: "" })) return
    const { selectionStart, selectionEnd, value } = input
    if (!readMention(input, scope)) {
      const prefix = canStartMentionAt(value, selectionStart) ? "@" : " @"
      input.setRangeText(prefix, selectionStart, selectionEnd, "end")
      onDraftChange({ text: input.value, selectedMemberIds })
    }
    dismissed.current = null
    input.focus()
    syncMention(input)
  }

  function pickMember(id: string, range?: Mention["range"]) {
    const input = ref.current
    if (
      !input ||
      disabled ||
      !membersById.has(id) ||
      ime.isComposing({ key: "" })
    )
      return
    const current = readMention(input, scope)
    if (range && (!current || !sameMention(trigger, current))) return
    if (current)
      input.setRangeText("", current.range.from, current.range.to, "end")
    const ids = selectedMemberIds.includes(id)
      ? selectedMemberIds
      : [...selectedMemberIds, id]
    closeMention()
    onDraftChange({ text: input.value, selectedMemberIds: ids })
    input.focus()
  }

  const query = trigger?.query.toLowerCase() ?? ""
  const headerGroups = trigger
    ? [
        {
          id: "members",
          label: t("GroupChat.mentionMembers"),
          items: room.members
            .map((member) => ({
              id: member.id,
              label: member.name,
              detail: detailById.get(member.id) ?? "",
            }))
            .filter(
              ({ label, detail }) =>
                !query ||
                label.toLowerCase().includes(query) ||
                detail.toLowerCase().includes(query)
            ),
          onSelect: pickMember,
        },
      ]
    : undefined

  return (
    <form
      className="space-y-2 border-t p-3"
      onSubmit={(event) => {
        event.preventDefault()
        const text = ref.current?.value
        if (
          disabled ||
          hasRemovedMember ||
          !text?.trim() ||
          ime.isComposing({ key: "" })
        )
          return
        closeMention()
        const submitter = (event.nativeEvent as SubmitEvent).submitter
        void send(
          {
            text,
            selectedMemberIds,
          },
          submitter instanceof HTMLButtonElement &&
            submitter.name === "continue"
        )
      }}
    >
      {selectedMemberIds.length > 0 && (
        <div
          role="group"
          aria-label={t("GroupChat.mentionSelectedMembers")}
          className="flex flex-wrap gap-1.5"
        >
          {selectedMemberIds.map((id) => {
            const member = membersById.get(id)
            const label =
              member?.name ?? t("GroupChat.mentionUnavailableMember", { id })
            const detail = detailById.get(id) ?? ""
            return (
              <span
                key={id}
                className="inline-flex max-w-full items-center gap-1.5 rounded-md border bg-muted ps-2 text-xs"
              >
                <span className="truncate" title={label}>
                  {label}
                </span>
                {detail && (
                  <span
                    className="truncate text-muted-foreground"
                    title={detail}
                  >
                    {detail}
                  </span>
                )}
                <Button
                  type="button"
                  size="icon-xs"
                  variant="ghost"
                  aria-label={t("GroupChat.mentionRemoveMember", {
                    member: detail ? label + " · " + detail : label,
                  })}
                  disabled={disabled}
                  onClick={() =>
                    onDraftChange({
                      text: ref.current?.value ?? "",
                      selectedMemberIds: selectedMemberIds.filter(
                        (selectedId) => selectedId !== id
                      ),
                    })
                  }
                >
                  <X aria-hidden />
                </Button>
              </span>
            )
          })}
        </div>
      )}
      {hasRemovedMember && (
        <p
          id={removedHintId}
          role="status"
          className="text-xs text-muted-foreground"
        >
          {t("GroupChat.mentionMembersRemoved")}
        </p>
      )}
      <div className="flex items-center gap-1 overflow-auto">
        <Button
          type="button"
          size="icon-sm"
          variant="ghost"
          aria-label={t("GroupChat.mentionOpen")}
          title={t("GroupChat.mentionOpen")}
          aria-expanded={Boolean(trigger)}
          aria-controls={trigger ? MENTION_HEADER_LISTBOX_ID : undefined}
          disabled={disabled}
          onMouseDown={(event) => event.preventDefault()}
          onClick={openMention}
        >
          <AtSign aria-hidden />
        </Button>
        {room.members.map((member) => (
          <Button
            key={member.id}
            type="button"
            disabled={disabled}
            size="sm"
            variant="ghost"
            title={detailById.get(member.id)}
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => pickMember(member.id)}
          >
            @{member.name}
          </Button>
        ))}
      </div>
      <div className="flex items-end gap-2">
        <textarea
          ref={ref}
          rows={2}
          disabled={disabled && !preparing}
          aria-label={t("GroupChat.title")}
          aria-describedby={[
            responseHintId,
            hasRemovedMember ? removedHintId : "",
            ambiguous ? ambiguousHintId : "",
          ]
            .filter(Boolean)
            .join(" ")}
          aria-controls={
            trigger
              ? MENTION_HEADER_LISTBOX_ID + " " + MENTION_LISTBOX_ID
              : undefined
          }
          aria-activedescendant={
            trigger ? (activeOption ?? undefined) : undefined
          }
          className="min-w-0 flex-1 resize-none rounded-lg border bg-background p-2 text-sm"
          onChange={(event) => {
            onDraftChange({
              text: event.currentTarget.value,
              selectedMemberIds,
            })
            if (!(event.nativeEvent as InputEvent).isComposing)
              syncMention(event.currentTarget)
          }}
          onSelect={(event) => syncMention(event.currentTarget)}
          onBlur={closeMention}
          onCompositionStart={(event) => {
            ime.props.onCompositionStart(event)
            closeMention()
            dismissed.current = null
          }}
          onCompositionEnd={(event) => {
            ime.props.onCompositionEnd()
            syncMention(event.currentTarget)
          }}
          onKeyDown={(event) => {
            if (ime.isComposing(event)) return
            const { key, repeat, shiftKey, altKey, ctrlKey, metaKey } = event
            if (
              trigger &&
              !(key === "Enter" && (shiftKey || altKey || ctrlKey || metaKey))
            ) {
              // Hold Enter even while the open picker is loading or empty.
              if (key === "Enter" && repeat) {
                event.preventDefault()
                return
              }
              if (
                popup.current?.onKeyDown(event.nativeEvent) ||
                key === "Enter"
              ) {
                event.preventDefault()
                return
              }
            }
            if (
              key === "Enter" &&
              !shiftKey &&
              !altKey &&
              !ctrlKey &&
              !metaKey
            ) {
              event.preventDefault()
              if (!repeat && !disabled && !hasRemovedMember)
                event.currentTarget.form?.requestSubmit()
            }
          }}
        />
        <DelegationParallelControl
          singleOutput={
            room.mode === "team" &&
            resolveEffectiveSinglePolicy(room) === "in_session"
          }
          onChooseWorkspace={onChooseWorkspace}
        />
        <Button disabled={disabled || hasRemovedMember} type="submit">
          {t("LiveFeedback.send")}
        </Button>
        {canContinue && (
          <Button
            name="continue"
            variant="outline"
            disabled={disabled || hasRemovedMember}
            type="submit"
          >
            {t("GroupChat.continueRound")}
          </Button>
        )}
      </div>
      {ambiguous && (
        <p
          id={ambiguousHintId}
          role="status"
          className="text-xs text-muted-foreground"
        >
          {t("GroupChat.mentionAmbiguous")}
        </p>
      )}
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
        <p id={responseHintId}>
          {t(
            room.mode === "group"
              ? "GroupChat.liveResponseHint"
              : "GroupChat.responseHint"
          )}
        </p>
        {room.mode === "group" && (
          <label className="flex items-center gap-2">
            <input
              type="checkbox"
              role="switch"
              checked={blind}
              disabled={disabled}
              aria-describedby={blindHintId}
              onChange={(event) => onBlindChange(event.currentTarget.checked)}
            />
            {t("GroupChat.blindMode")}
            <span id={blindHintId}>
              {t("GroupChat.blindDeadline", { seconds: 180 })}
            </span>
          </label>
        )}
      </div>
      {trigger && (
        <SuggestionPopup
          key={scope}
          ref={popup}
          state={trigger}
          anchorRef={ref}
          trackAnchorMotion={false}
          headerHint={
            room.mode === "group" ? t("GroupChat.mentionDirectHint") : undefined
          }
          headerGroups={headerGroups}
          tabs={workspacePath ? FILE_TABS : NO_TABS}
          tabLabels={{ file: fileLabel }}
          search={search}
          emptyLabel={t("Folder.chat.messageInput.mentionEmpty")}
          loadingLabel={t("Folder.chat.messageInput.mentionLoading")}
          listboxLabel={t("Folder.chat.messageInput.mentionListLabel")}
          moreLabel={t("Folder.chat.messageInput.mentionMore")}
          countLabel={(count) =>
            t("Folder.chat.messageInput.mentionCount", { count })
          }
          onActiveOptionChange={setActiveOption}
          onClose={closeMention}
          onSelect={(reference, { from, to }) => {
            const input = ref.current
            if (
              !input ||
              !sameMention(trigger, readMention(input, scope)) ||
              ime.isComposing({ key: "" })
            )
              return
            input.setRangeText(referenceToMarkdown(reference), from, to, "end")
            closeMention()
            onDraftChange({ text: input.value, selectedMemberIds })
            input.focus()
          }}
        />
      )}
    </form>
  )
}
