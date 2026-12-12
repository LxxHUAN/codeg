"use client"

import { createContext, useContext, useRef, type ReactNode } from "react"

type WorktreeAction = React.RefObject<(() => void) | null>
const WorktreeActionContext = createContext<WorktreeAction | null>(null)

/** The transcript may open the branch menu's dialog only in its own composer. */
export function ConversationWorktreeScope({
  children,
}: {
  children: ReactNode
}) {
  const ref = useRef<(() => void) | null>(null)
  return <WorktreeActionContext value={ref}>{children}</WorktreeActionContext>
}

export function useConversationWorktreeAction() {
  return useContext(WorktreeActionContext)
}
