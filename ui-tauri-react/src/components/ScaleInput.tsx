import { useEffect, useId, useState } from "react";
import { Input } from "@/components/ui/input";
import { DISPLAY_SCALE_PRESETS } from "@/shared/display-scales";

const MIN_SCALE = 0.5;
const MAX_SCALE = 4;

function formatScaleValue(value: number): string {
  return Number.isFinite(value) ? String(Number(value.toFixed(4))) : "";
}

function parseScale(value: string): number | null {
  const parsed = Number.parseFloat(value);
  if (!Number.isFinite(parsed) || parsed < MIN_SCALE || parsed > MAX_SCALE) return null;
  return parsed;
}

export function ScaleInput({
  value,
  onChange,
  label,
}: {
  value: number;
  onChange: (value: number) => void;
  label: string;
}) {
  const listId = useId();
  const [text, setText] = useState(() => formatScaleValue(value));
  const [focused, setFocused] = useState(false);

  useEffect(() => {
    if (!focused) setText(formatScaleValue(value));
  }, [value, focused]);

  return (
    <div className="flex items-center gap-1">
      <Input
        type="number"
        min={MIN_SCALE}
        max={MAX_SCALE}
        step={0.01}
        list={listId}
        aria-label={label}
        value={text}
        onFocus={() => setFocused(true)}
        onBlur={() => {
          setFocused(false);
          setText(formatScaleValue(value));
        }}
        onChange={(event) => {
          const next = event.target.value;
          setText(next);
          const parsed = parseScale(next);
          if (parsed !== null) onChange(parsed);
        }}
        className="w-24"
      />
      <span className="text-xs text-muted-foreground">x</span>
      <datalist id={listId}>
        {DISPLAY_SCALE_PRESETS.map((preset) => (
          <option key={preset} value={Number(preset.toFixed(4))} />
        ))}
      </datalist>
    </div>
  );
}
