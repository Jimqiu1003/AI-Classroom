import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Catalog } from "../types";

/** 课程目录轮询、拖入文件与统一的 action 包装。 */
export function useCatalogData() {
  const [data, setData] = useState<Catalog>({
      root: "",
      lessons: [],
      courses: [],
    });
  const [pending, setPending] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const lastRevision = useRef(-1);
  const storageOperation = useRef(false);

  async function refresh() {
    if (storageOperation.current) return;
    setPending(await invoke<string[]>("dropped_files"));
    const v = await invoke<number>("revision");
    if (v !== lastRevision.current) {
      setData(await invoke<Catalog>("catalog"));
      lastRevision.current = v;
    }
  }

  useEffect(() => {
    refresh().catch((e) => setError(String(e)));
    const timer = setInterval(
      () => refresh().catch((e) => setError(String(e))),
      4000,
    );
    return () => clearInterval(timer);
  }, []);

  async function action(fn: () => Promise<unknown>) {
    if (storageOperation.current) return;
    setBusy(true);
    setError("");
    try {
      await fn();
      await refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  return {
    data,
    setData,
    pending,
    busy,
    setBusy,
    error,
    setError,
    storageOperation,
    refresh,
    action,
  };
}
