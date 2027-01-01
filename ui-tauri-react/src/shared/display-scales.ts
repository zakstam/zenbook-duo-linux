/**
 * Suggested display scales. Any scale from 0.5 to 4 is accepted by the UI and
 * installer; these are only quick-pick suggestions alongside the number input.
 */
export const DISPLAY_SCALE_PRESETS = [1, 1.25, 4 / 3, 1.5, 5 / 3, 1.75, 2] as const;

/** Label such as "1.0x", "1.25x", "1.67x" or "1.75x": at most two decimals, whole numbers keep one. */
export function formatDisplayScale(scale: number): string {
  if (Number.isInteger(scale)) return `${scale.toFixed(1)}x`;
  return `${Number(scale.toFixed(2))}x`;
}
