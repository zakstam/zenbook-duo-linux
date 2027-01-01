import { getCurrentWindow, type Theme } from "@tauri-apps/api/window";
import { settingsApi } from "@/lib/tauri-adapters";
import type { CustomTheme, ThemePreference } from "@/types/duo";

export const THEME_PREFERENCES = ["system", "light", "dark", "custom"] as const satisfies readonly ThemePreference[];
export type ExplicitThemePreference = Extract<ThemePreference, "light" | "dark">;
export type ResolvedThemePreference = "system" | ExplicitThemePreference;

export const DEFAULT_CUSTOM_THEME: CustomTheme = {
  background: "#171821",
  surface: "#242531",
  foreground: "#ececf3",
  muted: "#9b9caa",
  accent: "#5fd4c8",
  onAccent: "#10201e",
  border: "#383a4a",
  danger: "#f27474",
  success: "#6fce8f",
};

const HEX_COLOR = /^#[0-9a-fA-F]{6}$/;
const CUSTOM_THEME_KEYS: (keyof CustomTheme)[] = [
  "background",
  "surface",
  "foreground",
  "muted",
  "accent",
  "onAccent",
  "border",
  "danger",
  "success",
];

export function isHexColor(value: unknown): value is string {
  return typeof value === "string" && HEX_COLOR.test(value);
}

export function normalizeCustomTheme(value: unknown): CustomTheme {
  const source = value && typeof value === "object" ? (value as Partial<CustomTheme>) : {};
  const theme = { ...DEFAULT_CUSTOM_THEME };
  for (const key of CUSTOM_THEME_KEYS) {
    if (isHexColor(source[key])) {
      theme[key] = source[key]!;
    }
  }
  return theme;
}

export function isThemePreference(value: unknown): value is ThemePreference {
  return typeof value === "string" && THEME_PREFERENCES.includes(value as ThemePreference);
}

export function normalizeThemePreference(value: unknown): ThemePreference {
  return isThemePreference(value) ? value : "system";
}

export function toNextTheme(value: unknown): ThemePreference {
  return normalizeThemePreference(value);
}

function relativeLuminance(hex: string): number {
  const channels = [1, 3, 5].map((offset) => parseInt(hex.slice(offset, offset + 2), 16) / 255);
  const linear = channels.map((channel) =>
    channel <= 0.03928 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4,
  );
  return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2];
}

function mixHex(first: string, second: string, weightOfSecond: number): string {
  const channels = [1, 3, 5].map((offset) => {
    const a = parseInt(first.slice(offset, offset + 2), 16);
    const b = parseInt(second.slice(offset, offset + 2), 16);
    return Math.round(a + (b - a) * weightOfSecond)
      .toString(16)
      .padStart(2, "0");
  });
  return `#${channels.join("")}`;
}

const CUSTOM_CSS_VARIABLES = [
  "--background",
  "--foreground",
  "--card",
  "--card-foreground",
  "--popover",
  "--popover-foreground",
  "--primary",
  "--primary-foreground",
  "--secondary",
  "--secondary-foreground",
  "--muted",
  "--muted-foreground",
  "--accent",
  "--accent-foreground",
  "--destructive",
  "--border",
  "--input",
  "--ring",
  "--chart-1",
  "--chart-2",
  "--chart-3",
  "--chart-4",
  "--chart-5",
  "--sidebar",
  "--sidebar-foreground",
  "--sidebar-primary",
  "--sidebar-primary-foreground",
  "--sidebar-accent",
  "--sidebar-accent-foreground",
  "--sidebar-border",
  "--sidebar-ring",
];

/** Apply or clear the custom palette overrides on the document root. */
export function applyCustomThemeToDocument(value: unknown, enabled: boolean): void {
  const root = document.documentElement;
  if (!enabled) {
    for (const name of CUSTOM_CSS_VARIABLES) {
      root.style.removeProperty(name);
    }
    root.style.removeProperty("color-scheme");
    return;
  }
  const theme = normalizeCustomTheme(value);
  const isLight = relativeLuminance(theme.background) > 0.45;
  const accentSoft = mixHex(theme.surface, theme.accent, 0.16);
  const mutedSurface = mixHex(theme.surface, theme.background, 0.35);
  const secondary = mixHex(theme.surface, theme.foreground, 0.06);
  const values: Record<string, string> = {
    "--background": theme.background,
    "--foreground": theme.foreground,
    "--card": theme.surface,
    "--card-foreground": theme.foreground,
    "--popover": theme.surface,
    "--popover-foreground": theme.foreground,
    "--primary": theme.accent,
    "--primary-foreground": theme.onAccent,
    "--secondary": secondary,
    "--secondary-foreground": theme.foreground,
    "--muted": mutedSurface,
    "--muted-foreground": theme.muted,
    "--accent": accentSoft,
    "--accent-foreground": theme.foreground,
    "--destructive": theme.danger,
    "--border": theme.border,
    "--input": theme.border,
    "--ring": theme.accent,
    "--chart-1": theme.accent,
    "--chart-2": theme.success,
    "--chart-3": theme.muted,
    "--chart-4": theme.danger,
    "--chart-5": mixHex(theme.accent, theme.foreground, 0.35),
    "--sidebar": theme.background,
    "--sidebar-foreground": theme.foreground,
    "--sidebar-primary": theme.accent,
    "--sidebar-primary-foreground": theme.onAccent,
    "--sidebar-accent": mixHex(theme.background, theme.accent, 0.14),
    "--sidebar-accent-foreground": theme.foreground,
    "--sidebar-border": theme.border,
    "--sidebar-ring": theme.accent,
  };
  for (const [name, value] of Object.entries(values)) {
    root.style.setProperty(name, value);
  }
  root.style.colorScheme = isLight ? "light" : "dark";
}

export async function resolveThemeForPreference(
  value: unknown,
  customTheme?: unknown,
): Promise<ResolvedThemePreference> {
  const preference = normalizeThemePreference(value);
  if (preference === "custom") {
    const theme = normalizeCustomTheme(customTheme);
    return relativeLuminance(theme.background) > 0.45 ? "light" : "dark";
  }
  if (preference !== "system") return preference;

  return ((await getBackendSystemTheme()) ??
    (await getNativeSystemTheme()) ??
    "system") as ResolvedThemePreference;
}

export function nextExplicitTheme(resolvedTheme: string | undefined): ExplicitThemePreference {
  return resolvedTheme === "dark" ? "light" : "dark";
}

export function isExplicitThemePreference(value: unknown): value is ExplicitThemePreference {
  return value === "light" || value === "dark";
}

export async function getBackendSystemTheme(): Promise<ExplicitThemePreference | null> {
  try {
    const theme = await settingsApi.getSystemTheme();
    return isExplicitThemePreference(theme) ? theme : null;
  } catch (err) {
    console.warn("Failed to read backend system theme:", err);
    return null;
  }
}

export async function getNativeSystemTheme(): Promise<ExplicitThemePreference | null> {
  try {
    const theme = await getCurrentWindow().theme();
    return isExplicitThemePreference(theme) ? theme : null;
  } catch (err) {
    console.warn("Failed to read native system theme:", err);
    return null;
  }
}

export async function onNativeSystemThemeChanged(
  handler: (theme: ExplicitThemePreference) => void,
): Promise<() => void> {
  try {
    return await getCurrentWindow().onThemeChanged(({ payload }: { payload: Theme }) => {
      if (isExplicitThemePreference(payload)) {
        handler(payload);
      }
    });
  } catch (err) {
    console.warn("Failed to listen for native system theme changes:", err);
    return () => {};
  }
}
