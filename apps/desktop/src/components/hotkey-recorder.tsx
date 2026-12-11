// Click, then press the new hotkey. Every global hotkey is released while
// listening, so pressing one here doesn't start a dictation. It's made of
// modifiers with Space or an F-key, or (on macOS) of modifiers alone, taken as
// they're let go. Letters, numbers and every other key are refused, so a hotkey
// never gets in the way of typing. A shortcut the OS already uses is refused
// with the reason (see lib/reserved-hotkeys.ts). An optional hotkey (`onClear`)
// can be unset.

import * as React from "react";

import { Button, Hotkey, Kbd } from "@/components/ui";
import { reservedBy, systemName } from "@/lib/reserved-hotkeys";
import { useSettings } from "@/lib/settings";
import { api, on } from "@/lib/tauri";
import { cn, hotkeyParts, isMac } from "@/lib/utils";

const MODIFIER_CODES = new Set([
  "ShiftLeft",
  "ShiftRight",
  "ControlLeft",
  "ControlRight",
  "AltLeft",
  "AltRight",
  "MetaLeft",
  "MetaRight",
  "OSLeft",
  "OSRight",
]);

/** The held modifiers, as accelerator names. The platform's primary one is stored portably, so settings carry across OSes. */
function modifiers(e: KeyboardEvent): string[] {
  const mods: string[] = [];
  if (isMac ? e.metaKey : e.ctrlKey) mods.push("CommandOrControl");
  if (isMac ? e.ctrlKey : e.metaKey) mods.push(isMac ? "Control" : "Super");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  return mods;
}

/** The only keys a hotkey can have besides modifiers. */
const KEY = /^(Space|F\d{1,2})$/;

/** "⌘ ⇧ Space", for messages. */
const spoken = (accelerator: string) => hotkeyParts(accelerator).join(" ");

/**
 * `onChange` resolves true once the new hotkey is saved (saving registers it);
 * false puts the saved ones back.
 */
export function HotkeyRecorder({
  value,
  onChange,
  onClear,
  align = "end",
}: {
  value: string;
  onChange: (accelerator: string) => Promise<boolean>;
  onClear?: () => void;
  align?: "end" | "center";
}) {
  const { toast } = useSettings();
  const [listening, setListening] = React.useState(false);
  /** What's held right now: modifiers, plus the key when the combination is refused. */
  const [held, setHeld] = React.useState<string[]>([]);

  React.useEffect(() => {
    if (!listening) return;
    let done = false;
    let mods: string[] = [];
    /** Fn is down (macOS). */
    let fn = false;
    /** The modifiers held, if nothing else has been pressed with them: the hotkey, if they're let go that way. */
    let alone: string | null = null;
    /** Another key was pressed, so letting go of the modifiers means nothing. */
    let spoiled = false;
    void api.hotkeySuspend(true);
    const finish = async (next: string | null) => {
      if (done) return;
      done = true;
      setListening(false);
      setHeld([]);
      // Saving registers the new hotkey; otherwise take the old one back.
      if (!next || !(await onChange(next))) await api.hotkeySuspend(false).catch(() => {});
    };
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.repeat) return;
      mods = modifiers(e);
      if (e.key === "Escape" && mods.length === 0) return void finish(null);
      if (MODIFIER_CODES.has(e.code)) {
        onHeld(e.code);
        return;
      }
      alone = null;
      spoiled = mods.length > 0 || fn;
      if (!KEY.test(e.code)) {
        return toast(`Oops, ${spoken([...(fn ? ["Fn"] : []), ...mods, e.code].join("+"))} won’t work here. Try another!`);
      }
      if (fn && e.code === "Space") return toast("Oops, Fn and Space won’t work together. Try another!");
      const acc = [...mods, e.code].join("+");
      // Space alone would stop you typing spaces anywhere.
      if (acc === "Space") return toast(`Oops, Space needs a key like ${isMac ? "⌥" : "Ctrl"} with it. Try another!`);
      setHeld(acc.split("+"));
      const owner = reservedBy(acc);
      if (owner) return toast(`Oops, ${spoken(acc)} is already used for ${owner}. Try another!`);
      void finish(acc);
    };
    /** A modifier went down; `code` is its key. */
    const onHeld = (code: string) => {
      const all = fn ? ["Fn", ...mods] : mods;
      setHeld(all);
      // One key alone is that key (Right ⌥); a few can be on either side.
      if (isMac && !spoiled) alone = all.length === 1 ? code : all.join("+");
    };
    /** A modifier was let go. */
    const onLetGo = () => {
      if (alone) {
        return void finish(alone);
      }
      if (mods.length === 0 && !fn) spoiled = false;
      setHeld(fn ? ["Fn", ...mods] : mods);
    };
    const onKeyUp = (e: KeyboardEvent) => {
      mods = modifiers(e);
      if (MODIFIER_CODES.has(e.code)) onLetGo();
    };
    const onFn = (down: boolean) => {
      if (done || down === fn) return;
      fn = down;
      if (down) onHeld("Fn");
      else onLetGo();
    };
    // The OS acts on its own shortcuts (⌘Space, ⌘Tab, Win+L) before the window
    // sees the key, usually by taking focus. Modifiers still held means that's what happened.
    const onBlur = () => {
      // Letting go of Fn can open the emoji picker, which takes focus.
      if (alone === "Fn") return void finish("Fn");
      if (mods.length) toast(`Oops, ${systemName} already uses that one. Try another!`);
      void finish(null);
    };
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("keyup", onKeyUp, true);
    window.addEventListener("blur", onBlur);
    const unlistenFn = on.fnKey(onFn);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("keyup", onKeyUp, true);
      window.removeEventListener("blur", onBlur);
      void unlistenFn.then((f) => f());
      void finish(null);
    };
    // onChange is stable enough for one listening session.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [listening]);

  const start = () => {
    setListening(true);
  };

  return (
    <div className={cn("flex max-w-full flex-col gap-1.5", align === "center" ? "items-center text-center" : "items-end text-right")}>
      <div className="flex flex-wrap items-center gap-2">
        {listening ? (
          <span
            aria-live="polite"
            className="flex h-8 items-center gap-1.5 rounded-md border border-primary/40 bg-primary/5 px-2.5 text-xs text-muted-foreground"
          >
            {held.length ? (
              <>
                {hotkeyParts(held.join("+")).map((part, i) => (
                  <Kbd key={i}>{part}</Kbd>
                ))}
                {held.every((k) => ["CommandOrControl", "Control", "Super", "Alt", "Shift", "Fn"].includes(k)) && (
                  <Kbd className="border-dashed text-muted-foreground">…</Kbd>
                )}
              </>
            ) : (
              <>
                Press a shortcut… <Kbd>Esc</Kbd> to cancel
              </>
            )}
          </span>
        ) : value ? (
          <Hotkey accelerator={value} />
        ) : (
          <span className="text-xs text-muted-foreground">Not set</span>
        )}
        {!listening && (
          <Button variant="outline" size="sm" onClick={start}>
            {value ? "Change" : "Set"}
          </Button>
        )}
        {!listening && value && onClear && (
          <Button variant="ghost" size="sm" onClick={onClear}>
            Remove
          </Button>
        )}
      </div>
      {/^Fn\b/.test(value) && !listening && (
        <p className="max-w-72 text-xs leading-relaxed text-muted-foreground">
          If Fn also opens emoji or switches language, set “Press 🌐 key to” to Do Nothing in System Settings → Keyboard.
        </p>
      )}
    </div>
  );
}
