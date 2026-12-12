import {
  findSuggestionMatch,
  type SuggestionMatch,
  type Trigger,
} from "@tiptap/suggestion"

import { canStartMentionAt } from "@/lib/mention-prefix"

export { canStartMentionAt } from "@/lib/mention-prefix"

/**
 * Tiptap's suggestion matcher with a prefix rule that CJK text can satisfy.
 *
 * Upstream ships `allowedPrefixes: [" "]`, and it joins that array straight into
 * a character class (`^[<chars>\0]?$`) — so the option can express neither a
 * Unicode property escape nor anything needing an escape, and its only literal
 * is an ASCII space. Chinese, Japanese and Korean put no spaces between words,
 * so `帮我看下@美术…` — the natural way to write the mention — never triggered
 * the panel at all. Everything except the prefix test is upstream's: we disable
 * that one check (its only other effect) and re-apply our own, reading the
 * preceding character from the same place upstream does (the text node's own
 * text, so an `@` typed right after a reference badge still counts as "start of
 * text node" rather than inheriting the badge's rendered label).
 */
export function findMentionMatch(config: Trigger): SuggestionMatch {
  const match = findSuggestionMatch({ ...config, allowedPrefixes: null })
  if (!match) return null

  // Upstream only returns a match when `nodeBefore` is a text node, and it
  // measures from that node's text: `textFrom = $position.pos - text.length`,
  // `match.index = match.range.from - textFrom`.
  const node = config.$position.nodeBefore
  const text = node?.isText ? (node.text ?? "") : ""
  const index = match.range.from - (config.$position.pos - text.length)
  return canStartMentionAt(text, index) ? match : null
}
