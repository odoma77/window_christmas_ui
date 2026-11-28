import { invoke, SeelenCommand } from "@seelen-ui/lib";
import { settings } from "../../../../state/mod";
import type { AppFolderSettings, ClockWidgetSettings, SeelenWegSettings, SnowSettings } from "@seelen-ui/lib/types";

/** Native app folder widget settings (root `appFolder`). */
export function getAppFolderConfig(): AppFolderSettings {
  return settings.value.appFolder;
}

export function patchAppFolderConfig(patch: Partial<AppFolderSettings>) {
  settings.value = {
    ...settings.value,
    appFolder: { ...settings.value.appFolder, ...patch },
  };
}

/** Native clock and weather widget settings (root `clockWidget`). */
export function getClockConfig(): ClockWidgetSettings {
  return settings.value.clockWidget;
}

export function patchClockConfig(patch: Partial<ClockWidgetSettings>) {
  settings.value = {
    ...settings.value,
    clockWidget: { ...settings.value.clockWidget, ...patch },
  };
}

/** Native snow settings (root `snow`). */
export function getSnowConfig(): SnowSettings {
  return settings.value.snow;
}

export function patchSnowConfig(patch: Partial<SnowSettings>) {
  settings.value = {
    ...settings.value,
    snow: { ...settings.value.snow, ...patch },
  };
}

/**
 * Patches the SeelenWeg configuration with partial updates.
 * This helper function simplifies updating the weg settings by handling
 * the nested structure automatically.
 *
 * @example
 * patchWegConfig({ enabled: true, margin: 10 });
 */
export function patchWegConfig(patch: Partial<SeelenWegSettings>) {
  settings.value = {
    ...settings.value,
    byWidget: {
      ...settings.value.byWidget,
      "@seelen/weg": {
        ...settings.value.byWidget["@seelen/weg"],
        ...patch,
      },
    },
  };
}

/**
 * Gets the current SeelenWeg configuration
 */
export function getWegConfig(): SeelenWegSettings {
  return settings.value.byWidget["@seelen/weg"];
}

/**
 * Imports pinned items from Windows taskbar
 */
export async function importFromWindowsTaskbar(): Promise<number> {
  return await invoke(SeelenCommand.WegImportPinnedTaskbarItems);
}
