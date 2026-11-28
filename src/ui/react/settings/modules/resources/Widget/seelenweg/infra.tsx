import {
  HideMode,
  SeelenWegMode,
  SeelenWegSide,
  SnowAmount,
  WegAttentionReveal,
  WegGlassMode,
  WegMiddleClickAction,
  WegRenderer,
} from "@seelen-ui/lib/types";
import { Icon } from "libs/ui/react/components/Icon/index.tsx";
import { $is_touch_primary } from "libs/ui/react/utils/signals";
import { Button, Input, InputNumber, message, Select, Switch, Tooltip } from "antd";
import { useTranslation } from "react-i18next";

import { OptionsFromEnum } from "../../../shared/utils/app.ts";
import {
  getAppFolderConfig,
  getClockConfig,
  getSnowConfig,
  getWegConfig,
  importFromWindowsTaskbar,
  patchAppFolderConfig,
  patchClockConfig,
  patchSnowConfig,
  patchWegConfig,
} from "./application.ts";
import { getDevTools } from "../../../developer/application.ts";

import { SettingsGroup, SettingsOption, SettingsSubGroup } from "../../../../components/SettingsBox/index.tsx";
import Compact from "antd/es/space/Compact";

export const SeelenWegSettings = () => {
  const settings = getWegConfig();
  const appFolder = getAppFolderConfig();
  const clock = getClockConfig();
  const snow = getSnowConfig();
  const isTouchPrimary = $is_touch_primary.value;
  const devTools = getDevTools();

  const { t } = useTranslation();

  const handleImportTaskbarItems = async () => {
    try {
      const count = await importFromWindowsTaskbar();
      if (count === 0) {
        message.info(t("weg.import_no_items"));
      } else {
        message.success(t("weg.import_success", { count }));
      }
    } catch (error) {
      message.error(t("weg.import_error"));
      console.error("Failed to import taskbar items:", error);
    }
  };

  return (
    <>
      <SettingsGroup>
        <SettingsOption
          label={t("weg.renderer.label")}
          action={
            <Select
              style={{ width: "160px" }}
              value={settings.renderer}
              options={[
                { value: WegRenderer.Webview, label: t("weg.renderer.webview") },
                { value: WegRenderer.Native, label: t("weg.renderer.native") },
              ]}
              onChange={(value) => patchWegConfig({ renderer: value })}
            />
          }
        />
        <SettingsOption
          label={t("weg.glass_mode.label")}
          action={
            <Select
              style={{ width: "160px" }}
              value={settings.glassMode}
              disabled={settings.renderer !== WegRenderer.Native}
              options={[
                { value: WegGlassMode.Acrylic, label: t("weg.glass_mode.acrylic") },
                { value: WegGlassMode.Clear, label: t("weg.glass_mode.clear") },
              ]}
              onChange={(value) => patchWegConfig({ glassMode: value })}
            />
          }
        />
      </SettingsGroup>

      <SettingsGroup>
        <SettingsSubGroup label={t("app_folder.label")}>
          <SettingsOption>
            <div>{t("app_folder.enabled")}</div>
            <Switch
              checked={appFolder.enabled}
              onChange={(value) => patchAppFolderConfig({ enabled: value })}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("weg.glass_mode.label")}</div>
            <Select
              style={{ width: "160px" }}
              value={appFolder.glassMode}
              options={[
                { value: WegGlassMode.Acrylic, label: t("weg.glass_mode.acrylic") },
                { value: WegGlassMode.Clear, label: t("weg.glass_mode.clear") },
              ]}
              onChange={(value) => patchAppFolderConfig({ glassMode: value })}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("app_folder.title")}</div>
            <Input
              style={{ width: "160px" }}
              value={appFolder.title}
              onChange={(e) => patchAppFolderConfig({ title: (e.target as HTMLInputElement).value })}
            />
          </SettingsOption>
        </SettingsSubGroup>
      </SettingsGroup>

      <SettingsGroup>
        <SettingsSubGroup label={t("clock_widget.label")}>
          <SettingsOption>
            <div>{t("clock_widget.enabled")}</div>
            <Switch
              checked={clock.enabled}
              onChange={(value) => patchClockConfig({ enabled: value })}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("weg.glass_mode.label")}</div>
            <Select
              style={{ width: "160px" }}
              value={clock.glassMode}
              options={[
                { value: WegGlassMode.Acrylic, label: t("weg.glass_mode.acrylic") },
                { value: WegGlassMode.Clear, label: t("weg.glass_mode.clear") },
              ]}
              onChange={(value) => patchClockConfig({ glassMode: value })}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("clock_widget.weather")}</div>
            <Switch
              checked={clock.weather}
              onChange={(value) => patchClockConfig({ weather: value })}
            />
          </SettingsOption>
        </SettingsSubGroup>
      </SettingsGroup>

      <SettingsGroup>
        <SettingsSubGroup label={t("snow.label")}>
          <SettingsOption>
            <div>{t("snow.enabled")}</div>
            <Switch
              checked={snow.enabled}
              onChange={(value) => patchSnowConfig({ enabled: value })}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("snow.amount.label")}</div>
            <Select
              style={{ width: "160px" }}
              value={snow.amount}
              options={[
                { value: SnowAmount.Light, label: t("snow.amount.light") },
                { value: SnowAmount.Normal, label: t("snow.amount.normal") },
                { value: SnowAmount.Heavy, label: t("snow.amount.heavy") },
              ]}
              onChange={(value) => patchSnowConfig({ amount: value })}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("snow.on_windows")}</div>
            <Switch
              checked={snow.onWindows}
              onChange={(value) => patchSnowConfig({ onWindows: value })}
            />
          </SettingsOption>
        </SettingsSubGroup>
      </SettingsGroup>

      <SettingsGroup>
        <SettingsSubGroup label={t("weg.label")}>
          <SettingsOption>
            <div>{t("weg.width")}</div>
            <Select
              style={{ width: "120px" }}
              value={settings.mode}
              options={OptionsFromEnum(t, SeelenWegMode, "weg.mode")}
              onChange={(value) => patchWegConfig({ mode: value })}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("weg.dock_side")}</div>
            <Compact>
              {Object.values(SeelenWegSide).map((side) => (
                <Button
                  key={side}
                  type={side === settings.position ? "primary" : "default"}
                  onClick={() => patchWegConfig({ position: side })}
                >
                  <Icon iconName={`CgToolbar${side}`} size={18} />
                </Button>
              ))}
            </Compact>
          </SettingsOption>
          <SettingsOption>
            <div>{t("weg.margin")}</div>
            <InputNumber
              value={settings.margin}
              onChange={(value) => patchWegConfig({ margin: value || 0 })}
              min={0}
              max={40}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("weg.padding")}</div>
            <InputNumber
              value={settings.padding}
              onChange={(value) => patchWegConfig({ padding: value || 0 })}
              min={0}
              max={40}
            />
          </SettingsOption>
        </SettingsSubGroup>
      </SettingsGroup>

      <SettingsGroup>
        <SettingsSubGroup
          label={
            <SettingsOption>
              <b>{t("weg.auto_hide")}</b>
              {/* disabled on touch devices: autohide requires hover/pointer events that touchscreens don't fire */}
              <Tooltip title={isTouchPrimary ? t("weg.auto_hide_touch_disabled") : undefined}>
                <Select
                  style={{ width: "120px" }}
                  value={settings.hideMode}
                  options={OptionsFromEnum(t, HideMode, "weg.hide_mode")}
                  onChange={(value) => patchWegConfig({ hideMode: value })}
                  disabled={isTouchPrimary}
                />
              </Tooltip>
            </SettingsOption>
          }
        >
          <SettingsOption>
            <span>{t("weg.delay_to_show")} (ms)</span>
            <InputNumber
              value={settings.delayToShow}
              min={0}
              max={10000}
              disabled={settings.hideMode === HideMode.Never || isTouchPrimary}
              onChange={(value) => patchWegConfig({ delayToShow: value || 0 })}
            />
          </SettingsOption>
          <SettingsOption>
            <span>{t("weg.delay_to_hide")} (ms)</span>
            <InputNumber
              value={settings.delayToHide}
              min={0}
              max={10000}
              disabled={settings.hideMode === HideMode.Never || isTouchPrimary}
              onChange={(value) => patchWegConfig({ delayToHide: value || 0 })}
            />
          </SettingsOption>
          <SettingsOption>
            <span>{t("weg.reveal_on_attention.label")}</span>
            <Select
              style={{ width: "160px" }}
              value={settings.revealOnAttention}
              options={OptionsFromEnum(t, WegAttentionReveal, "weg.reveal_on_attention")}
              disabled={settings.hideMode === HideMode.Never || isTouchPrimary}
              onChange={(value) => patchWegConfig({ revealOnAttention: value })}
            />
          </SettingsOption>
        </SettingsSubGroup>
      </SettingsGroup>

      <SettingsGroup>
        <SettingsSubGroup label={t("weg.filtering")}>
          <SettingsOption>
            <div>{t("weg.items.temporal_visibility.label")}</div>
            <Select
              style={{ width: "120px" }}
              value={settings.temporalItemsVisibility}
              options={[
                { value: "All", label: t("weg.items.temporal_visibility.all") },
                {
                  value: "OnMonitor",
                  label: t("weg.items.temporal_visibility.on_monitor"),
                },
              ]}
              onChange={(value) => patchWegConfig({ temporalItemsVisibility: value })}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("weg.items.pinned_visibility.label")}</div>
            <Select
              style={{ width: "120px" }}
              value={settings.pinnedItemsVisibility}
              options={[
                {
                  value: "Always",
                  label: t("weg.items.pinned_visibility.always"),
                },
                {
                  value: "WhenPrimary",
                  label: t("weg.items.pinned_visibility.when_primary"),
                },
              ]}
              onChange={(value) => patchWegConfig({ pinnedItemsVisibility: value })}
            />
          </SettingsOption>
        </SettingsSubGroup>
      </SettingsGroup>

      <SettingsGroup>
        <SettingsSubGroup label={t("weg.items.label")}>
          <SettingsOption>
            <div>{t("weg.items.size")}</div>
            <InputNumber
              value={settings.size}
              onChange={(value) => patchWegConfig({ size: value || 0 })}
              min={16}
              max={128}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("weg.items.gap")}</div>
            <InputNumber
              value={settings.spaceBetweenItems}
              onChange={(value) => patchWegConfig({ spaceBetweenItems: value || 0 })}
              min={0}
              max={40}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("weg.items.show_window_title")}</div>
            <Switch
              checked={settings.showWindowTitle}
              onChange={(value) => patchWegConfig({ showWindowTitle: value })}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("weg.items.show_instance_counter")}</div>
            <Switch
              checked={settings.showInstanceCounter}
              onChange={(value) => patchWegConfig({ showInstanceCounter: value })}
            />
          </SettingsOption>
          <SettingsOption>
            <div>{t("weg.items.split_windows")}</div>
            <Switch
              checked={settings.splitWindows}
              onChange={(value) => patchWegConfig({ splitWindows: value })}
            />
          </SettingsOption>
        </SettingsSubGroup>
      </SettingsGroup>

      <SettingsGroup>
        <SettingsOption
          label={t("weg.items.middle_click_action.label")}
          action={
            <Select
              style={{ width: "160px" }}
              value={settings.middleClickAction}
              options={[
                {
                  value: WegMiddleClickAction.CloseApp,
                  label: t("weg.items.middle_click_action.close_app"),
                },
                {
                  value: WegMiddleClickAction.OpenNewInstance,
                  label: t("weg.items.middle_click_action.open_new_instance"),
                },
              ]}
              onChange={(value) => patchWegConfig({ middleClickAction: value })}
            />
          }
        />
      </SettingsGroup>

      {devTools && (
        <SettingsGroup>
          <SettingsOption>
            <b>{t("weg.show_end_task")}</b>
            <Switch
              checked={settings.showEndTask}
              onChange={(value) => patchWegConfig({ showEndTask: value })}
            />
          </SettingsOption>
        </SettingsGroup>
      )}

      <SettingsGroup>
        <SettingsOption>
          <div>{t("weg.import_from_taskbar.label")}</div>
          <Button onClick={handleImportTaskbarItems}>
            {t("weg.import_from_taskbar.button")}
          </Button>
        </SettingsOption>
      </SettingsGroup>
    </>
  );
};
