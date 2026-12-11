// Phone-monitoring helpers: alert beep, vibration and a screen wake lock while a sequence runs.
import { useEffect, useState } from "react";

let audio: AudioContext | undefined;

/**
 * Create/resume the AudioContext. Browsers only allow audio after a user gesture, so call this
 * from click handlers (Start, Resume, "Test alert").
 */
export function unlockAudio() {
  try {
    audio ??= new AudioContext();
    if (audio.state === "suspended") void audio.resume();
  } catch {
    /* no WebAudio */
  }
}

/** Short beep (two pulses for critical alerts). */
export function beep(critical = false) {
  if (!audio || audio.state !== "running") return;
  const pulses = critical ? 3 : 2;
  const t0 = audio.currentTime;
  for (let i = 0; i < pulses; i++) {
    const osc = audio.createOscillator();
    const gain = audio.createGain();
    osc.type = "square";
    osc.frequency.value = critical ? 1200 : 880;
    const start = t0 + i * 0.25;
    gain.gain.setValueAtTime(0.0001, start);
    gain.gain.exponentialRampToValueAtTime(0.25, start + 0.01);
    gain.gain.exponentialRampToValueAtTime(0.0001, start + 0.15);
    osc.connect(gain).connect(audio.destination);
    osc.start(start);
    osc.stop(start + 0.16);
  }
}

export function vibrate(critical = false) {
  try {
    navigator.vibrate?.(critical ? [300, 100, 300, 100, 300] : [200, 100, 200]);
  } catch {
    /* unsupported */
  }
}

export type WakeState = "unsupported" | "off" | "on" | "denied";

/** Hold a screen wake lock while `active`, re-acquiring it when the page becomes visible again. */
export function useWakeLock(active: boolean): WakeState {
  const supported = typeof navigator !== "undefined" && "wakeLock" in navigator;
  const [state, setState] = useState<WakeState>(supported ? "off" : "unsupported");

  useEffect(() => {
    if (!supported || !active) {
      if (supported) setState("off");
      return;
    }
    let sentinel: WakeLockSentinel | undefined;
    let cancelled = false;
    const acquire = async () => {
      if (document.visibilityState !== "visible" || (sentinel && !sentinel.released)) return;
      try {
        sentinel = await navigator.wakeLock.request("screen");
        if (cancelled) {
          void sentinel.release();
          return;
        }
        setState("on");
        sentinel.addEventListener("release", () => !cancelled && setState("off"));
      } catch {
        // Needs a secure context (HTTPS or localhost) and a visible page.
        setState("denied");
      }
    };
    void acquire();
    const onVis = () => void acquire();
    document.addEventListener("visibilitychange", onVis);
    return () => {
      cancelled = true;
      document.removeEventListener("visibilitychange", onVis);
      void sentinel?.release();
    };
  }, [active, supported]);

  return state;
}
