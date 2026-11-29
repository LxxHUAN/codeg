export function isRegularTodoCandidate(
  conversationId: number | null,
  summary:
    | { kind: string; parent_id?: number | null; source?: string | null }
    | null
    | undefined,
  specialDraft = false
): boolean {
  if (conversationId == null) return !specialDraft
  if (!summary) return true // The backend context checks rows absent from the list.
  return (
    (summary.kind === "regular" || summary.kind === "chat") &&
    summary.parent_id == null &&
    summary.source !== "personal_agent"
  )
}
