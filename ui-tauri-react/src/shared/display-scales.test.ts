// Run with: node --test src/shared/*.test.ts (Node strips the types).
import assert from "node:assert/strict";
import { test } from "node:test";

import {
  DISPLAY_SCALE_PRESETS,
  formatDisplayScale,
} from "./display-scales.ts";

test("suggested scales include 1.75 and stay sorted", () => {
  assert.ok(DISPLAY_SCALE_PRESETS.includes(1.75));
  assert.ok(DISPLAY_SCALE_PRESETS.every((value, index) => index === 0 || DISPLAY_SCALE_PRESETS[index - 1] < value));
});

test("labels read as the user picks them", () => {
  assert.deepEqual(
    DISPLAY_SCALE_PRESETS.map(formatDisplayScale),
    ["1.0x", "1.25x", "1.33x", "1.5x", "1.67x", "1.75x", "2.0x"],
  );
  assert.equal(formatDisplayScale(1.234), "1.23x");
  assert.equal(formatDisplayScale(1.75), "1.75x");
});
