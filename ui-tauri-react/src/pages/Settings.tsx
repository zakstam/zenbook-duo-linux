import { useEffect, useState } from "react";
import { useStoreSelector, useDispatch } from "@/lib/store";
import {
  autosavePersistedSetting,
  createSettingsDraft,
  patchSettingsDraft,
  saveSettingsDraft,
} from "@/lib/settings-service";
import type { CustomTheme, DuoSettings, ThemePreference } from "@/types/duo";
import { normalizeCustomTheme } from "@/lib/theme";
import { useTheme } from "next-themes";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Label } from "@/components/ui/label";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { useUsbMediaRemap } from "@/hooks/use-usb-media-remap";
import { canonicalDisplayScale, displayScaleOptions, formatDisplayScale } from "@/shared/display-scales";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { IconBattery, IconDeviceFloppy, IconKeyboard, IconPlayerPause, IconPlayerPlay, IconRotate } from "@tabler/icons-react";

const CUSTOM_THEME_FIELDS: Array<{ key: keyof CustomTheme; label: string }> = [
  { key: "background", label: "Background" },
  { key: "surface", label: "Surface" },
  { key: "foreground", label: "Text" },
  { key: "muted", label: "Muted text" },
  { key: "accent", label: "Accent" },
  { key: "onAccent", label: "On accent" },
  { key: "border", label: "Border" },
  { key: "danger", label: "Danger" },
  { key: "success", label: "Success" },
];

export default function Settings() {
  const connectionType = useStoreSelector((s) => s.status.connectionType);
  // Backlight sleep uses GNOME's idle monitor; other desktops don't run it.
  const onGnome = useStoreSelector((s) => s.status.desktop === "gnome");
  const settings = useStoreSelector((s) => s.settings);
  const dispatch = useDispatch();
  const { setTheme } = useTheme();
  const [saving, setSaving] = useState(false);
  const [autosavingSwitch, setAutosavingSwitch] = useState<
    Partial<
      Record<
        | "startOnBootMinimized"
        | "invertSensorRotation"
        | "dockNotifications"
        | "invertMicLed"
        | "hideTrayIcon",
        boolean
      >
    >
  >({});
  const [localSettings, setLocalSettings] = useState<DuoSettings>(() =>
    createSettingsDraft(settings),
  );
  const [settingsDirty, setSettingsDirty] = useState(false);
  const {
    isUsb,
    remapBusy,
    remapDesired,
    remapStatus,
    statusLabel,
    setEnabled,
    togglePause,
  } = useUsbMediaRemap({
    settings: localSettings,
    onSettingsSaved: (settings) => {
      setLocalSettings(settings);
      setSettingsDirty(false);
    },
  });

  useEffect(() => {
    if (!settingsDirty) {
      setLocalSettings(createSettingsDraft(settings));
    }
  }, [settingsDirty, settings]);

  const updateLocal = (key: keyof DuoSettings, value: unknown) => {
    setSettingsDirty(true);
    setLocalSettings((prev) => patchSettingsDraft(prev, key, value));
  };

  const customTheme = normalizeCustomTheme(localSettings.customTheme);

  const updateCustomTheme = (key: keyof CustomTheme, value: string) => {
    updateLocal("customTheme", { ...customTheme, [key]: value });
  };

  const saveSwitchSetting = async (
    key:
      | "startOnBootMinimized"
      | "invertSensorRotation"
      | "dockNotifications"
      | "invertMicLed"
      | "hideTrayIcon",
    value: boolean,
    successMessage: string,
  ) => {
    const previousSettings = localSettings;
    const nextSettings = { ...localSettings, [key]: value };
    const hadOtherDraftChanges = settingsDirty;

    setLocalSettings(nextSettings);
    setAutosavingSwitch((prev) => ({ ...prev, [key]: true }));

    try {
      await autosavePersistedSetting(key, value, dispatch);
      setSettingsDirty(hadOtherDraftChanges);
      toast.success(successMessage);
    } catch (err) {
      console.error(`Failed to save ${key}:`, err);
      setLocalSettings(previousSettings);
      toast.error("Failed to save setting");
    } finally {
      setAutosavingSwitch((prev) => ({ ...prev, [key]: false }));
    }
  };

  const handleSave = async () => {
    setSaving(true);
    try {
      await saveSettingsDraft(localSettings, dispatch, setTheme);
      setSettingsDirty(false);

      toast.success("Settings saved");
    } catch (err) {
      console.error("Failed to save settings:", err);
      toast.error("Failed to save settings");
    } finally {
      setSaving(false);
    }
  };

  return (
    <div>
      <div className="mb-6">
        <h1 className="text-xl font-semibold tracking-tight">Settings</h1>
        <p className="mt-1 text-sm text-muted-foreground">
          Configure default behavior and preferences
        </p>
      </div>

      <div className="glass-card rounded-xl p-5">
        <div className="mb-5 flex items-center justify-between gap-4">
          <div className="flex items-center gap-2.5">
            <div className="flex size-7 items-center justify-center rounded-lg bg-primary/10 text-primary">
              <IconDeviceFloppy className="size-3.5" stroke={1.75} />
            </div>
            <h3 className="text-[13px] font-semibold text-foreground">
              Defaults
            </h3>
          </div>
          <Button onClick={handleSave} disabled={saving} size="sm" className="gap-2">
            <IconDeviceFloppy className="size-3.5" stroke={1.5} />
            {saving ? "Saving..." : "Save"}
          </Button>
        </div>

        <div className="space-y-5">
          <SettingRow label="Default Backlight Level" description="Applied when the keyboard connects">
            <Select
              value={String(localSettings.defaultBacklight)}
              onValueChange={(v) => updateLocal("defaultBacklight", parseInt(v))}
            >
              <SelectTrigger className="w-48">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="0">0 - Off</SelectItem>
                <SelectItem value="1">1 - Low</SelectItem>
                <SelectItem value="2">2 - Medium</SelectItem>
                <SelectItem value="3">3 - High</SelectItem>
              </SelectContent>
            </Select>
          </SettingRow>

          <div className="h-px bg-border/50" />

          {onGnome && (
          <>
          <SettingRow
            label="Backlight Sleep"
            description="Turn the keyboard backlight off after no input; any key, touch or pointer movement turns it back on"
          >
            <Select
              value={String(localSettings.keyboardBacklightIdleSecs)}
              onValueChange={(v) => updateLocal("keyboardBacklightIdleSecs", parseInt(v))}
            >
              <SelectTrigger className="w-48">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="0">Never</SelectItem>
                <SelectItem value="15">After 15 seconds</SelectItem>
                <SelectItem value="30">After 30 seconds</SelectItem>
                <SelectItem value="60">After 1 minute</SelectItem>
                <SelectItem value="120">After 2 minutes</SelectItem>
                <SelectItem value="300">After 5 minutes</SelectItem>
              </SelectContent>
            </Select>
          </SettingRow>

          <div className="h-px bg-border/50" />
          </>
          )}

          <SettingRow label="Default Display Scale" description="Scale factor for newly connected displays">
            <Select
              value={String(canonicalDisplayScale(localSettings.defaultScale))}
              onValueChange={(v) => updateLocal("defaultScale", parseFloat(v))}
            >
              <SelectTrigger className="w-48">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {displayScaleOptions(localSettings.defaultScale).map((scale) => (
                  <SelectItem key={scale} value={String(scale)}>
                    {formatDisplayScale(scale)} ({Math.round(scale * 100)}%)
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </SettingRow>

          <div className="h-px bg-border/50" />

          <SettingRow label="Theme" description="Application appearance">
            <Select
              value={localSettings.theme}
              onValueChange={(v) => updateLocal("theme", v as ThemePreference)}
            >
              <SelectTrigger className="w-48">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="system">System</SelectItem>
                <SelectItem value="dark">Dark</SelectItem>
                <SelectItem value="light">Light</SelectItem>
                <SelectItem value="custom">Custom</SelectItem>
              </SelectContent>
            </Select>
          </SettingRow>

          {localSettings.theme === "custom" && (
            <SettingRow
              label="Custom colours"
              description="Used by the Control Panel and the KDE OSD"
            >
              <div className="grid w-full max-w-md grid-cols-2 gap-x-4 gap-y-2 sm:grid-cols-3">
                {CUSTOM_THEME_FIELDS.map(({ key, label }) => (
                  <label
                    key={key}
                    className="flex items-center justify-between gap-2 rounded-lg bg-muted/40 px-2.5 py-1.5 text-[11px] text-muted-foreground"
                  >
                    <span>{label}</span>
                    <input
                      type="color"
                      value={customTheme[key]}
                      onChange={(event) => updateCustomTheme(key, event.target.value)}
                      aria-label={`${label} colour`}
                      className="h-6 w-8 cursor-pointer rounded border border-border bg-transparent p-0.5"
                    />
                  </label>
                ))}
              </div>
            </SettingRow>
          )}

          <div className="h-px bg-border/50" />

          <SettingRow
            label="Start on boot"
            description="Open at login hidden in the system tray"
          >
            <Switch
              checked={localSettings.startOnBootMinimized}
              onCheckedChange={(checked) =>
                void saveSwitchSetting(
                  "startOnBootMinimized",
                  checked,
                  checked ? "Start on boot enabled" : "Start on boot disabled",
                )
              }
              disabled={autosavingSwitch.startOnBootMinimized}
            />
          </SettingRow>

          <div className="h-px bg-border/50" />

          <SettingRow
            label="Hide tray icon"
            description="Run without a tray icon; starting minimized does nothing and closing the app quits it"
          >
            <Switch
              checked={localSettings.hideTrayIcon}
              onCheckedChange={(checked) =>
                void saveSwitchSetting(
                  "hideTrayIcon",
                  checked,
                  checked ? "Tray icon hidden" : "Tray icon shown",
                )
              }
              disabled={autosavingSwitch.hideTrayIcon}
            />
          </SettingRow>
        </div>
      </div>

      <div className="mt-5 glass-card rounded-xl p-5">
        <div className="mb-5 flex items-center gap-2.5">
          <div className="flex size-7 items-center justify-center rounded-lg bg-amber-500/10 text-amber-600 dark:bg-amber-400/10 dark:text-amber-300">
            <IconBattery className="size-3.5" stroke={1.75} />
          </div>
          <h3 className="text-[13px] font-semibold text-foreground">
            Power
          </h3>
        </div>

        <SettingRow
          label="Long-session battery limit"
          description="Used by the Long session battery mode (Shift+Super+B on KDE); minimum 70%"
        >
          <Select
            value={String(localSettings.batteryChargeLow)}
            onValueChange={(v) => updateLocal("batteryChargeLow", parseInt(v, 10))}
          >
            <SelectTrigger className="w-48">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {Array.from(new Set([70, 75, 80, 85, 90, 95, localSettings.batteryChargeLow]))
                .sort((a, b) => a - b)
                .map((value) => (
                  <SelectItem key={value} value={String(value)}>
                    {value}%
                  </SelectItem>
                ))}
            </SelectContent>
          </Select>
        </SettingRow>

        <p className="mt-4 rounded-lg bg-muted/50 px-3 py-2 text-[12px] text-muted-foreground">
          On KDE, Shift+Super+B opens the battery OSD: Normal (100%), AC only (hold at the current
          level), and Long session (the limit above). Shift+Super+P cycles Eco → Equilibrated →
          Supremacy → RAW; RAW needs AC and at least 40% battery and falls back to Supremacy when
          AC is unplugged or the battery drops below 30%.
        </p>
      </div>

      <div className="mt-5 glass-card rounded-xl p-5">
        <div className="mb-5 flex items-center gap-2.5">
          <div className="flex size-7 items-center justify-center rounded-lg bg-purple-500/10 text-purple-500 dark:bg-purple-400/10 dark:text-purple-400">
            <IconRotate className="size-3.5" stroke={1.75} />
          </div>
          <h3 className="text-[13px] font-semibold text-foreground">
            Rotation
          </h3>
        </div>

        <SettingRow
          label="Flip sensor left/right"
          description="Enable when physical left/right rotation goes the opposite direction for your hardware"
        >
          <Switch
            checked={localSettings.invertSensorRotation}
            onCheckedChange={(checked) =>
              void saveSwitchSetting(
                "invertSensorRotation",
                checked,
                checked ? "Sensor rotation flipped" : "Sensor rotation restored",
              )
            }
            disabled={autosavingSwitch.invertSensorRotation}
          />
        </SettingRow>
      </div>

      <div className="mt-5 glass-card rounded-xl p-5">
        <div className="mb-5 flex items-center gap-2.5">
          <div className="flex size-7 items-center justify-center rounded-lg bg-teal-500/10 text-teal-500 dark:bg-teal-400/10 dark:text-teal-400">
            <IconKeyboard className="size-3.5" stroke={1.75} />
          </div>
          <h3 className="text-[13px] font-semibold text-foreground">
            Keyboard
          </h3>
        </div>

        <div className="space-y-4">
          <SettingRow
            label="USB Media Remap"
            description="Maps F1-F3/F5-F6 to media and brightness keys while docked"
            labelExtra={
              connectionType === "bluetooth" ? (
                <Badge
                  className="border-amber-500/20 bg-amber-500/10 text-amber-700 dark:border-amber-400/25 dark:bg-amber-400/10 dark:text-amber-200"
                >
                  Unavailable on bluetooth
                </Badge>
              ) : null
            }
          >
            <div className="flex items-center gap-3">
              <Switch
                checked={remapDesired ?? remapStatus.running}
                onCheckedChange={setEnabled}
                disabled={!isUsb || remapBusy || remapDesired !== null}
              />
              <span className="text-[12px] text-muted-foreground">
                {statusLabel}
              </span>
              {remapStatus.running && remapDesired === null && (
                <Button
                  size="sm"
                  variant={remapStatus.paused ? "default" : "outline"}
                  className="gap-1.5"
                  onClick={togglePause}
                >
                  {remapStatus.paused ? (
                    <><IconPlayerPlay className="size-3.5" stroke={1.5} /> Resume</>
                  ) : (
                    <><IconPlayerPause className="size-3.5" stroke={1.5} /> Pause</>
                  )}
                </Button>
              )}
              {remapStatus.running && remapStatus.paused && (
                <Badge
                  className="border-amber-500/20 bg-amber-500/10 text-amber-700 dark:border-amber-400/25 dark:bg-amber-400/10 dark:text-amber-200"
                >
                  Paused
                </Badge>
              )}
              {(remapBusy || remapDesired !== null) && <Spinner className="text-muted-foreground" />}
            </div>
          </SettingRow>

          <p className="rounded-lg bg-muted/50 px-3 py-2 text-[12px] text-muted-foreground">
            Requires admin approval and restarts input handling while enabled.
            You can pause/resume from the button above or from the system tray.
            For a keyboard shortcut, add a compositor keybinding that runs{" "}
            <code className="rounded bg-muted px-1 py-0.5 text-[11px]">
              zenbook-duo-control --toggle-remap-pause
            </code>.
          </p>

          <div className="h-px bg-border/50" />

          <SettingRow
            label="Attach/detach notifications"
            description="Show a pop-up when the keyboard is attached or detached"
          >
            <Switch
              checked={localSettings.dockNotifications}
              onCheckedChange={(checked) =>
                void saveSwitchSetting(
                  "dockNotifications",
                  checked,
                  checked
                    ? "Attach/detach notifications enabled"
                    : "Attach/detach notifications disabled",
                )
              }
              disabled={autosavingSwitch.dockNotifications}
            />
          </SettingRow>

          <div className="h-px bg-border/50" />

          <SettingRow
            label="Invert microphone LED"
            description="Light the mic-mute LED while the microphone is on instead of muted"
          >
            <Switch
              checked={localSettings.invertMicLed}
              onCheckedChange={(checked) =>
                void saveSwitchSetting(
                  "invertMicLed",
                  checked,
                  checked ? "Microphone LED inverted" : "Microphone LED restored",
                )
              }
              disabled={autosavingSwitch.invertMicLed}
            />
          </SettingRow>
        </div>
      </div>

    </div>
  );
}

function SettingRow({
  label,
  description,
  labelExtra,
  children,
}: {
  label: string;
  description?: string;
  labelExtra?: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <div className="flex items-center justify-between gap-4">
      <div>
        <div className="flex items-center gap-2">
          <Label className="text-[13px] font-medium">{label}</Label>
          {labelExtra}
        </div>
        {description && (
          <p className="mt-0.5 text-[12px] text-muted-foreground">{description}</p>
        )}
      </div>
      {children}
    </div>
  );
}
