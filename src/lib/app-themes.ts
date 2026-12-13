import { THEME_COLORS, THEME_COLOR_PREVIEW } from "./theme-presets"

// Application-only presets must not enter the persisted folder/canvas palette.
export const APP_NAME = "GV-Agent"
export const GV_THEME = "gv-agent"
export const APP_THEMES = [GV_THEME, ...THEME_COLORS] as const
export type AppThemeColor = (typeof APP_THEMES)[number]

export function resolveAppTheme(value: string | null): AppThemeColor {
  return APP_THEMES.find((color) => color === value) ?? GV_THEME
}

export function themeSwatch(color: AppThemeColor) {
  return color === GV_THEME
    ? "linear-gradient(115deg, #002fa7 60%, #ffca28 60%)"
    : THEME_COLOR_PREVIEW[color]
}
