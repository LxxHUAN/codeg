import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { BotLook } from "@/lib/types"

import {
  __activeFacesForTests,
  __resetFaceMotionForTests,
  startFaceMotion,
} from "./bot-face-motion"
import { faceMarkup, poseAt, restFace } from "./bot-shapes"

const SVG_NS = "http://www.w3.org/2000/svg"
const shape = "ring"
const small = false
const state = (look: BotLook) => ({ shape, small, look, glance: null })
const reports = new Map<Element, (visible: boolean) => void>()
const cleanups: (() => void)[] = []

class ViewportObserver {
  private target?: Element

  constructor(private readonly callback: IntersectionObserverCallback) {}

  observe(target: Element) {
    this.target = target
    reports.set(target, (visible) => {
      this.callback(
        [{ target, isIntersecting: visible } as IntersectionObserverEntry],
        this as unknown as IntersectionObserver
      )
    })
  }

  disconnect() {
    if (this.target) reports.delete(this.target)
  }
}

function mountFace(id: string, look: BotLook) {
  const svg = document.createElementNS(SVG_NS, "svg")
  const art = document.createElementNS(SVG_NS, "g")
  art.innerHTML = restFace(shape, look, small)
  svg.append(art)
  document.body.append(svg)
  const motion = startFaceMotion(art, id)
  motion.set(state(look))
  cleanups.push(() => {
    motion.dispose()
    svg.remove()
  })
  return {
    art,
    motion,
    report: (visible: boolean) => reports.get(svg)!(visible),
  }
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.stubGlobal("IntersectionObserver", ViewportObserver)
})

afterEach(() => {
  for (const cleanup of cleanups.splice(0)) cleanup()
  __resetFaceMotionForTests()
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

describe("face motion outside the viewport", () => {
  it("cancels the shared frame as soon as the last face leaves", () => {
    const thinking = mountFace("first-face", "thinking")
    const working = mountFace("second-face", "working")
    expect(vi.getTimerCount()).toBe(1)

    thinking.report(false)
    expect(__activeFacesForTests()).toBe(1)
    expect(vi.getTimerCount()).toBe(1)
    working.report(false)
    expect(__activeFacesForTests()).toBe(0)
    expect(vi.getTimerCount()).toBe(0)

    thinking.motion.set(state("working"))
    working.motion.aim([1, 0])
    vi.advanceTimersByTime(2_000)
    expect(vi.getTimerCount()).toBe(0)
    thinking.report(true)
    expect(vi.getTimerCount()).toBe(1)
  })

  it("draws a continuing look at its elapsed phase on reentry", () => {
    const id = "moving-face"
    const { art, report } = mountFace(id, "working")
    vi.advanceTimersByTime(500)
    report(false)
    vi.advanceTimersByTime(600)

    const expected = document.createElementNS(SVG_NS, "g")
    expected.innerHTML = faceMarkup(
      shape,
      "working",
      poseAt(shape, "working", 1.1),
      small,
      id
    )
    report(true)
    expect(art.querySelector(".pa-face-lids path")?.getAttribute("d")).toBe(
      expected.querySelector(".pa-face-lids path")!.getAttribute("d")
    )
    expect(vi.getTimerCount()).toBe(1)
  })

  it.each(["done", "failed"] as const)(
    "draws the terminal %s pose immediately when the look finished offscreen",
    (look) => {
      const { art, motion, report } = mountFace("returning-face", "idle")
      report(false)
      motion.set(state("thinking"))
      vi.advanceTimersByTime(500)
      motion.set(state(look))
      vi.advanceTimersByTime(1_100)

      report(true)
      expect(art.querySelector("use")?.getAttribute("href")).toBe(
        `#pa-face-def-ring-${look}-f`
      )
      expect(vi.getTimerCount()).toBe(0)
    }
  )
})
