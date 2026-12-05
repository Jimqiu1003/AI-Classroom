import React from "react";
import { StorageSettings } from "./StorageSettings";
import { EnvironmentSettings } from "./EnvironmentSettings";
import { ProcessingModes } from "./FirstRunNotice";
import { CloudSettings } from "./CloudSettings";
import type { Catalog, Route } from "./types";
import type { Preferences } from "./hooks/usePreferences";
import type { SettingsState } from "./hooks/useSettingsData";

/** 设置页外壳：外观、存储、运行环境与云端服务。 */
export function SettingsView({
  prefs,
  settings,
  data,
  busy,
  run,
  route,
  setCloud,
  refreshCloudAttempts,
}: {
  prefs: Preferences;
  settings: SettingsState;
  data: Catalog;
  busy: boolean;
  run: (fn: () => Promise<unknown>) => void;
  route: Route;
  setCloud: (value: boolean) => void;
  refreshCloudAttempts: () => void;
}) {
  return (
    <>
      <h2>设置</h2>
      <p className="page-lede">调整处理方式、外观、数据位置与云端服务。</p>
      <ProcessingModes prefs={prefs} />
      <div className="settings-group">
        <h3>外观与阅读</h3>
        <label>
          外观
          <select
            value={prefs.theme}
            onChange={(e) => {
              prefs.setTheme(e.target.value);
              localStorage.setItem("classroom.theme", e.target.value);
            }}
          >
            <option value="system">跟随 Windows</option>
            <option value="light">浅色</option>
            <option value="dark">深色</option>
          </select>
        </label>
        <label>
          阅读正文字号{" "}
          <select
            value={prefs.font}
            onChange={(e) => {
              prefs.setFont(Number(e.target.value));
              localStorage.setItem("classroom.font", e.target.value);
            }}
          >
            {[15, 16, 18, 20].map((size) => (
              <option key={size} value={size}>
                {size} px
              </option>
            ))}
          </select>
        </label>
      </div>
      <StorageSettings
        data={data}
        busy={busy}
        settings={settings}
      />
      <CloudSettings
        prefs={prefs}
        busy={busy}
        run={run}
        route={route}
        setCloud={setCloud}
        refreshCloudAttempts={refreshCloudAttempts}
      />
      <EnvironmentSettings data={data} prefs={prefs} settings={settings} />
    </>
  );
}
