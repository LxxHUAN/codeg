import { readFile } from "node:fs/promises"
import { resolve } from "node:path"
import { TextDecoder } from "node:util"
import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import { expect, it, vi } from "vitest"
import messages from "@/i18n/messages/en.json"
import type {
  GroupChatDeliveryReceipt,
  GroupChatMessage,
  GroupChatRoom,
} from "@/lib/types"
import { GroupChatTimeline } from "../group-chat-timeline"

vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: async () => () => {},
}))

const createdAt = "2026-12-11T00:00:00Z"
const lead = {
  id: "lead",
  name: "Lead",
  short: "L",
  role: "lead",
  agentType: "codex",
  color: "gray",
  strengths: [],
}
const room: GroupChatRoom = {
  id: "room",
  title: "Engineering",
  mode: "group",
  lead,
  members: [{ ...lead, id: "reviewer", name: "Reviewer", role: "review" }],
  bindingRev: "1",
  collabDir: "wiki",
  maxRounds: 4,
  singleExecPolicy: "sub_acp",
  createdAt,
  updatedAt: createdAt,
}

it("labels revoked mentions, stopped deliveries, and free summary cancellations separately", () => {
  const base = {
    runId: "run",
    requestId: "message",
    targetMemberId: "reviewer",
    bindingRev: room.bindingRev,
  }
  const receipts: GroupChatDeliveryReceipt[] = [
    { ...base, receiptId: "revoked", status: "canceled_policy" },
    { ...base, receiptId: "stopped", status: "canceled" },
    {
      ...base,
      receiptId: "summary",
      targetMemberId: "lead",
      status: "canceled_policy",
      mentionFreeSummary: true,
    },
  ]
  const message: GroupChatMessage = {
    roomId: room.id,
    runId: base.runId,
    messageId: "message",
    roundNo: "1",
    seq: "1",
    senderKind: "member",
    memberId: "reviewer",
    senderSnapshot: { name: "Reviewer" },
    visibility: "public",
    kind: "chat",
    bodyMd: "Follow up on this review.",
    mentionMemberIds: [],
    mentionDeliveries: receipts.map((receipt) => ({
      ...receipt,
      status: "queued",
    })),
    createdAt,
  }
  const timeline = (
    mentionReceipts?: Map<string, GroupChatDeliveryReceipt>
  ) => (
    <NextIntlClientProvider locale="en" messages={messages} timeZone="UTC">
      <GroupChatTimeline
        room={room}
        items={[message]}
        deliveries={[]}
        mentionReceipts={mentionReceipts}
        legacy={null}
        pending={null}
        selected={null}
        privateRound={false}
        cacheKey={room.id}
        runId={base.runId}
        lastPublicSeq="1"
        onSelectWikiFile={() => {}}
      />
    </NextIntlClientProvider>
  )

  const notify = vi.spyOn(toast, "info").mockImplementation(() => "toast")
  try {
    const { rerender } = render(timeline())
    rerender(timeline(new Map(receipts.map((row) => [row.receiptId, row]))))

    expect(
      screen.getByText("@Reviewer · Canceled · Quota used, undelivered")
    ).toBeVisible()
    expect(screen.getByText("@Reviewer · Stopped")).toBeVisible()
    expect(
      screen.getByText("@Lead · Summary canceled before delivery")
    ).toBeVisible()
    expect(notify).toHaveBeenCalledWith("Stopped", { id: "stopped" })
  } finally {
    notify.mockRestore()
  }
})

const locales = [
  "ar",
  "de",
  "en",
  "es",
  "fr",
  "ja",
  "ko",
  "pt",
  "zh-CN",
  "zh-TW",
]
const stoppedScripts: Partial<Record<string, RegExp>> = {
  ar: /\p{Script=Arabic}/u,
  ja: /\p{Script=Hiragana}|\p{Script=Katakana}|\p{Script=Han}/u,
  ko: /\p{Script=Hangul}/u,
  "zh-CN": /\p{Script=Han}/u,
  "zh-TW": /\p{Script=Han}/u,
}
const placeholders = (value: string) =>
  Array.from(value.matchAll(/\{([a-zA-Z]\w*)\}/g), ([, name]) => name).sort()

it.each(locales)(
  "keeps %s member mention labels complete and in UTF-8",
  async (locale) => {
    const bytes = await readFile(resolve("src/i18n/messages", `${locale}.json`))
    const text = new TextDecoder("utf-8", {
      fatal: true,
      ignoreBOM: true,
    }).decode(bytes)
    expect(text.startsWith("\uFEFF")).toBe(false)

    const reference: Record<string, string> = messages.GroupChat.memberMentions
    const translated: Record<string, string> =
      JSON.parse(text).GroupChat.memberMentions
    expect(Object.keys(translated).sort()).toEqual(
      Object.keys(reference).sort()
    )
    expect(translated).toHaveProperty("stopped")
    for (const [key, value] of Object.entries(translated)) {
      expect(typeof value, key).toBe("string")
      expect(value.trim(), key).not.toBe("")
      expect(value, key).not.toMatch(
        /[?\uFFFD]|(?:Ã[\u0080-\u00BF]|Â[\u0080-\u00BF]|â€)/u
      )
      expect(placeholders(value), key).toEqual(placeholders(reference[key]))
    }
    const script = stoppedScripts[locale]
    if (script) expect(translated.stopped).toMatch(script)
  }
)
