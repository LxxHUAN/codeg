"use client"

import { useLayoutEffect, useRef, useState, type RefObject } from "react"
import { closeHistory } from "@tiptap/pm/history"
import type { Node as ProseMirrorNode } from "@tiptap/pm/model"
import type { JSONContent } from "@tiptap/core"
import { LoaderCircle, WandSparkles } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { rewritePrompt, type PromptRewriteModel } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { AgentType } from "@/lib/types"
import { randomUUID } from "@/lib/utils"
import { textToInlineContent } from "./plain-text-content"
import type { RichComposerHandle } from "./rich-composer"

function prepareDraft(doc: ProseMirrorNode) {
  // Round-trip the actual atoms, including embedded-file ids and agent metadata.
  // Opaque tags keep attachment payloads and synthetic URIs out of the request.
  const prefix = "CODEG_REF_" + randomUUID() + "_"
  const references = new Map<string, JSONContent>()
  const text = doc.textBetween(0, doc.content.size, "\n", (node) => {
    if (node.type.name !== "reference") return "\n"
    const token = "[[" + prefix + references.size + "]]"
    references.set(token, node.toJSON())
    return token
  })
  const leadingSkill = [...references].find(
    ([token, node]) =>
      node.attrs?.refType === "skill" && text.trimStart().startsWith(token)
  )?.[0]

  return {
    text,
    restore(answer: string): JSONContent | null {
      const rewritten = answer.replace(/\r\n?/g, "\n").trim()
      if (!rewritten || (leadingSkill && !rewritten.startsWith(leadingSkill))) {
        return null
      }
      const seen = new Set<string>()
      const inline: JSONContent[] = []
      const tokenPattern = new RegExp("(\\[\\[" + prefix + "\\d+\\]\\])", "g")
      for (const part of rewritten.split(tokenPattern)) {
        const reference = references.get(part)
        if (!reference) {
          if (part.includes(prefix)) return null
          inline.push(...textToInlineContent(part))
          continue
        }
        if (seen.has(part)) return null
        seen.add(part)
        inline.push(reference)
      }
      if (
        seen.size !== references.size ||
        !inline.some((node) => node.type === "text" && node.text?.trim())
      )
        return null
      return { type: "doc", content: [{ type: "paragraph", content: inline }] }
    },
  }
}

interface PromptRewriteButtonProps {
  editorRef: RefObject<RichComposerHandle | null>
  agentType: AgentType | null
  model: PromptRewriteModel | null
  disabled: boolean
}

export function PromptRewriteButton({
  editorRef,
  agentType,
  model,
  disabled,
}: PromptRewriteButtonProps) {
  const t = useTranslations("PromptRewrite")
  const [pending, setPending] = useState(false)
  const [notice, setNotice] = useState("")
  const requestRef = useRef<symbol | null>(null)
  useLayoutEffect(
    () => () => {
      requestRef.current = null
    },
    []
  )

  async function handleRewrite() {
    const editor = editorRef.current?.getEditor()
    if (!editor || !agentType || disabled || requestRef.current) return
    const original = editor.state.doc
    if (!original.textContent.trim()) return

    const request = Symbol()
    const draft = prepareDraft(original)
    const isCurrentDraft = () =>
      requestRef.current === request &&
      editorRef.current?.getEditor() === editor &&
      editor.state.doc === original

    requestRef.current = request
    setPending(true)
    setNotice("")
    try {
      const result = await rewritePrompt({ agentType, model, text: draft.text })
      if (!isCurrentDraft()) return
      const rewritten = draft.restore(result.text)
      if (!rewritten) {
        toast.error(t("invalidResult"))
        return
      }
      const applied = editor
        .chain()
        .command(({ tr }) => {
          closeHistory(tr)
          return true
        })
        .setContent(rewritten)
        .focus("end")
        .run()
      if (!applied) {
        toast.error(t("invalidResult"))
        return
      }
      editor.view.dispatch(closeHistory(editor.state.tr))

      const details = [
        result.thinking === "minimum" ? t("minimumThinking") : "",
        result.thinking === "uncontrolled" ? t("uncontrolledThinking") : "",
        result.maxTurns == null ? t("uncontrolledTurns") : "",
      ]
        .filter(Boolean)
        .join(" ")
      if (details) {
        setNotice(details)
        toast.info(details)
      }
    } catch (error) {
      if (isCurrentDraft()) {
        toast.error(t("failed", { message: toErrorMessage(error) }))
      }
    } finally {
      if (requestRef.current === request) {
        requestRef.current = null
        setPending(false)
      }
    }
  }

  return (
    <Button
      type="button"
      variant="ghost"
      size="icon"
      className="h-8 w-8"
      aria-label={t("label")}
      aria-busy={pending}
      title={
        pending
          ? t("running")
          : [t("label"), notice].filter(Boolean).join(" · ")
      }
      disabled={disabled || !agentType || pending}
      onClick={() => void handleRewrite()}
    >
      {pending ? (
        <LoaderCircle className="size-4 animate-spin" />
      ) : (
        <WandSparkles className="size-4" />
      )}
    </Button>
  )
}
