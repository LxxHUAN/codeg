import { expect, it } from "vitest"

import { APP_THEMES } from "./app-themes"
import { normalizeFolderThemeColor, THEME_COLORS } from "./theme-presets"

it("adds GV Agent to the application choices while preserving the folder and canvas palette", () => {
  expect(APP_THEMES).toEqual(["gv-agent", ...THEME_COLORS])
  expect(THEME_COLORS).toHaveLength(12)
  expect(normalizeFolderThemeColor("gv-agent")).toBe("inherit")
})
