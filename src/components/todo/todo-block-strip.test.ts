import { describe, expect, it } from "vitest"
import { stripCodegTodoBlocks } from "./todo-block-strip"

describe("stripCodegTodoBlocks", () => {
  it.each(["<", "<c", "<codeg-"])("holds partial prefix %s", (prefix) => {
    expect(stripCodegTodoBlocks(`Hello ${prefix}`, true)).toEqual({
      cleanText: "Hello ",
      hadTodoBlock: false,
      hasPendingTag: true,
    })
  })

  it("holds an incomplete block", () => {
    expect(stripCodegTodoBlocks('Hello<codeg-todo>{"op":', true)).toEqual({
      cleanText: "Hello",
      hadTodoBlock: true,
      hasPendingTag: true,
    })
  })

  it.each([false, true])(
    "strips a truncated block in streaming=%s",
    (isStreaming) => {
      expect(
        stripCodegTodoBlocks(
          'Hello<codeg-todo>{"relation":"create_goal"',
          isStreaming
        )
      ).toEqual({
        cleanText: "Hello",
        hadTodoBlock: true,
        hasPendingTag: isStreaming,
      })
    }
  )

  it("strips an unclosed tag after a complete block in static text", () => {
    expect(
      stripCodegTodoBlocks(
        'Before<codeg-todo>{}</codeg-todo>After<CODEG-TODO {"relation":'
      ).cleanText
    ).toBe("BeforeAfter")
  })

  it("strips multiple case-insensitive blocks", () => {
    expect(
      stripCodegTodoBlocks(
        "Hello\n<CODEG-TODO>x</CODEG-TODO>\nWorld <codeg-todo>y</codeg-todo>"
      ).cleanText
    ).toBe("Hello\nWorld")
  })

  it("keeps text after a paired block with tag attributes", () => {
    expect(
      stripCodegTodoBlocks('A<codeg-todo data-x="1">{}</codeg-todo>B').cleanText
    ).toBe("AB")
  })

  it("preserves ordinary HTML and code", () => {
    const text = "<code>hello</code> and `<codeg-tag>`"
    expect(stripCodegTodoBlocks(text, true).cleanText).toBe(text)
  })

  it("preserves markdown paragraphs and fenced code blank lines", () => {
    const input =
      'Paragraph A.\n\nParagraph B.\n\n```ts\nconst a = 1\n\nconst b = 2\n```\n\n<codeg-todo>{"relation":"continue","ops":[]}</codeg-todo>'
    expect(stripCodegTodoBlocks(input).cleanText).toBe(
      "Paragraph A.\n\nParagraph B.\n\n```ts\nconst a = 1\n\nconst b = 2\n```"
    )
  })

  it("normalizes only the removed middle seam", () => {
    expect(
      stripCodegTodoBlocks("Para 1.\n\n<codeg-todo>{}</codeg-todo>\n\nPara 2.")
        .cleanText
    ).toBe("Para 1.\n\nPara 2.")
  })

  it("removes stray closes and truncated open prefixes in static text", () => {
    expect(
      stripCodegTodoBlocks("Keep</codeg-todo> text<codeg-tod", false).cleanText
    ).toBe("Keep text")
  })

  it("strips self-closing tags and preserves long newline seams", () => {
    expect(
      stripCodegTodoBlocks("A<codeg-todo/>B<CODEG-TODO />C").cleanText
    ).toBe("ABC")
    expect(
      stripCodegTodoBlocks("A\n\n\n<codeg-todo>{}</codeg-todo>\n\n\n\nB")
        .cleanText
    ).toBe("A\n\n\n\nB")
  })

  it("trims whitespace after a leading block", () => {
    expect(
      stripCodegTodoBlocks("<codeg-todo>{}</codeg-todo>  \nAnswer").cleanText
    ).toBe("Answer")
  })

  it("preserves indented content after leading blank lines", () => {
    expect(
      stripCodegTodoBlocks("<codeg-todo>{}</codeg-todo>\n\n    code").cleanText
    ).toBe("    code")
    expect(
      stripCodegTodoBlocks("<codeg-todo>{}</codeg-todo>  \nAnswer").cleanText
    ).toBe("Answer")
  })

  it("strips the shortest static truncated prefix", () => {
    expect(stripCodegTodoBlocks("Answer<codeg-to", false).cleanText).toBe(
      "Answer"
    )
  })
})
