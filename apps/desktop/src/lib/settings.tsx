// The settings window's shared state: settings (saved through Rust on every
// change), which API keys are stored, and a toast for errors.

import { WarningCircle } from "@phosphor-icons/react";
import { AnimatePresence, motion } from "motion/react";
import * as React from "react";

import { smooth } from "@/components/motion";
import { api, errorMessage, on, type SecretName, type Settings } from "./tauri";
import { setTheme } from "./theme";
import { isAndroid } from "./utils";

interface Ctx {
  settings: Settings;
  /** Apply a change and save it. Resolves false (and shows the error) if Rust rejected it. */
  update: (change: Partial<Settings> | ((s: Settings) => Settings)) => Promise<boolean>;
  /** Which keys are saved. Look one up with `keyName` in `lib/presets.ts`. */
  secrets: Partial<Record<SecretName, boolean>>;
  setSecret: (name: SecretName, value: string) => Promise<void>;
  toast: (message: string, tone?: "error" | "info") => void;
}

const SettingsContext = React.createContext<Ctx | null>(null);

export function useSettings(): Ctx {
  const ctx = React.useContext(SettingsContext);
  if (!ctx) throw new Error("useSettings outside SettingsProvider");
  return ctx;
}

export function SettingsProvider({ initial, children }: { initial: Settings; children: React.ReactNode }) {
  const [settings, setSettings] = React.useState(initial);
  const [secrets, setSecrets] = React.useState<Partial<Record<SecretName, boolean>>>({});
  const [toastState, setToast] = React.useState<{ message: string; tone: "error" | "info"; id: number } | null>(null);
  const latest = React.useRef(settings);
  latest.current = settings;

  const toast = React.useCallback((message: string, tone: "error" | "info" = "error") => {
    setToast({ message, tone, id: Date.now() });
  }, []);

  // Before paint, so a saved light/dark choice doesn't flash the OS one first.
  React.useLayoutEffect(() => setTheme(settings.theme), [settings.theme]);

  React.useEffect(() => {
    api.secretStatus().then(setSecrets, () => {});
    const unlisten = on.settingsChanged(setSettings);
    return () => void unlisten.then((f) => f());
  }, []);

  React.useEffect(() => {
    if (!toastState) return;
    const t = setTimeout(() => setToast(null), 5000);
    return () => clearTimeout(t);
  }, [toastState]);

  const update = React.useCallback(
    async (change: Partial<Settings> | ((s: Settings) => Settings)) => {
      const prev = latest.current;
      const next = typeof change === "function" ? change(prev) : { ...prev, ...change };
      setSettings(next);
      try {
        setSettings(await api.settingsSet(next));
        return true;
      } catch (e) {
        setSettings(prev);
        toast(errorMessage(e));
        return false;
      }
    },
    [toast],
  );

  const setSecret = React.useCallback(
    async (name: SecretName, value: string) => {
      try {
        await api.secretSet(name, value);
        setSecrets(await api.secretStatus());
        toast(value.trim() ? (isAndroid ? "Key saved, encrypted on this phone." : "Key saved to your system keychain.") : "Key removed.", "info");
      } catch (e) {
        toast(errorMessage(e));
      }
    },
    [toast],
  );

  return (
    <SettingsContext.Provider value={{ settings, update, secrets, setSecret, toast }}>
      {children}
      <AnimatePresence>
        {toastState && (
          <motion.div
            key={toastState.id}
            role="status"
            initial={{ opacity: 0, y: 8, scale: 0.96 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 4, scale: 0.98 }}
            transition={smooth}
            className={
              // Raised dark grey in both themes, so it stands out from the page. On a phone, above the dock.
              `fixed right-4 ${isAndroid ? "bottom-24" : "bottom-4"} z-50 flex max-w-sm items-start gap-2.5 rounded-lg border border-white/10 bg-[oklch(0.29_0.008_215)] px-4 py-3 text-sm wrap-anywhere text-white/90 shadow-xl`
            }
          >
            {toastState.tone === "error" && <WarningCircle aria-hidden className="size-5 shrink-0 text-red-400" />}
            <span className="min-w-0">{toastState.message}</span>
          </motion.div>
        )}
      </AnimatePresence>
    </SettingsContext.Provider>
  );
}
