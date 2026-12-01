import { create } from "zustand"
import type { MemberProfileDraft } from "./group-member-profile-editor"

interface WikiDraft {
  profiles: Record<string, MemberProfileDraft>
  rules: { text: string } | null
  rounds: { text: string } | null
}

export const EMPTY_WIKI_DRAFT: WikiDraft = {
  profiles: {},
  rules: null,
  rounds: null,
}

export const useWikiDrafts = create<Record<string, WikiDraft>>(() => ({}))

export function editWikiDraft(
  key: string,
  edit: (draft: WikiDraft) => WikiDraft
) {
  useWikiDrafts.setState((drafts) => {
    const next = edit(drafts[key] ?? EMPTY_WIKI_DRAFT)
    if (Object.keys(next.profiles).length || next.rules || next.rounds)
      return { ...drafts, [key]: next }
    if (!(key in drafts)) return drafts
    const kept = { ...drafts }
    delete kept[key]
    return kept
  }, true)
}
