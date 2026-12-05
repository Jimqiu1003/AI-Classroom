import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { defaults, type Provider } from "../lib/providers";
import type { GoUsage, Route } from "../types";

/** 提供商、模型、云端开关、外观与阅读设置。 */
export function usePreferences() {
  const saved = localStorage.getItem("classroom.provider");
  const [provider, setProvider] = useState<Provider>(
    saved && Object.hasOwn(defaults, saved) ? (saved as Provider) : "DeepSeek",
  );
  const [model, setModel] = useState(
    localStorage.getItem("classroom.model." + provider) ?? defaults[provider],
  );
  const [cloudLessons, setCloudLessons] = useState(
    localStorage.getItem("classroom.cloudLessons") === "true",
  );
  const [mode, setMode] = useState<"local" | "hybrid" | "cloud" | null>(() => {
    const value = localStorage.getItem("classroom.processingMode");
    return value === "local" || value === "hybrid" || value === "cloud" ? value : null;
  });
  const [classroomRoute, setClassroomRoute] = useState<Extract<Route, { provider: "DashScope" }> | null>(() => {
    try {
      return JSON.parse(localStorage.getItem("classroom.processingConnection") ?? "null");
    } catch {
      return null;
    }
  });
  function selectMode(next: "local" | "hybrid" | "cloud") {
    localStorage.setItem("classroom.processingMode", next);
    setMode(next);
  }
  function selectClassroomConnection(connection: Extract<Route, { provider: "DashScope" }>) {
    localStorage.setItem("classroom.processingConnection", JSON.stringify(connection));
    setClassroomRoute(connection);
  }
  const [apiStatus, setApiStatus] = useState("");
  const [keyStatus, setKeyStatus] = useState("");
  const [goUsage, setGoUsage] = useState<GoUsage | null>(null);
  const [goProtocol, setGoProtocol] = useState(
    localStorage.getItem("classroom.goProtocol") ?? "",
  );
  const [reuseConsole, setReuseConsole] = useState(
    localStorage.getItem("classroom.goReuseConsole") === "true",
  );
  const [secret, setSecret] = useState("");
  const [theme, setTheme] = useState(
    localStorage.getItem("classroom.theme") ?? "system",
  );
  const [font, setFont] = useState(
    Number(localStorage.getItem("classroom.font")) || 16,
  );
  const [compact, setCompact] = useState(
    matchMedia("(max-width: 1080px)").matches,
  );
  const [processingProfile, setProcessingProfile] = useState(() => localStorage.getItem("classroom.processingProfile") ?? "");

  useEffect(() => {
    let active = true;
    setKeyStatus("");
    invoke<string>("cloud_key_status", { provider })
      .then((status) => {
        if (active) setKeyStatus(status);
      })
      .catch(() => {
        if (active) setKeyStatus("unavailable");
      });
    return () => {
      active = false;
    };
  }, [provider]);

  useEffect(() => {
    const query = matchMedia("(max-width: 1080px)");
    const resize = () => setCompact(query.matches);
    query.addEventListener("change", resize);
    return () => query.removeEventListener("change", resize);
  }, []);
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  return {
    mode,
    selectMode,
    classroomRoute,
    selectClassroomConnection,
    provider,
    setProvider,
    model,
    setModel,
    cloudLessons,
    setCloudLessons,
    apiStatus,
    setApiStatus,
    keyStatus,
    setKeyStatus,
    goUsage,
    setGoUsage,
    goProtocol,
    setGoProtocol,
    reuseConsole,
    setReuseConsole,
    secret,
    setSecret,
    theme,
    setTheme,
    font,
    setFont,
    compact,
    processingProfile,
    setProcessingProfile,
  };
}

export type Preferences = ReturnType<typeof usePreferences>;
