import { useEffect, useRef, useState, type Dispatch, type KeyboardEvent, type SetStateAction } from "react";
import { libraryApi, type FrameStatus, type LibraryFrame } from "../../api";
import { StatePill } from "../../components";
import { basename, dateTime, num } from "../../format";

const BLINK_MS = 500; // ~2 fps
const PRELOAD = [1, -1, 2];

/**
 * Full-screen blink viewer. Keys: ←/→ previous/next, A accept, X reject, U unmark (pending),
 * Space play/pause, Esc close. Touch: swipe left/right.
 */
export function BlinkViewer({
  frames,
  index,
  setIndex,
  onStatus,
  onClose,
}: {
  frames: LibraryFrame[];
  index: number;
  setIndex: Dispatch<SetStateAction<number>>;
  onStatus: (f: LibraryFrame, s: FrameStatus) => Promise<void>;
  onClose: () => void;
}) {
  const [playing, setPlaying] = useState(false);
  const [advance, setAdvance] = useState(true);
  const [loaded, setLoaded] = useState<string>();
  const [failed, setFailed] = useState<string>();
  const root = useRef<HTMLDivElement>(null);
  const touch = useRef<{ x: number; y: number }>(undefined);
  const n = frames.length;
  const frame = frames[Math.min(index, n - 1)];
  const src = frame ? libraryApi.previewUrl(frame.id) : "";

  const go = (d: number) => setIndex((i) => (((i + d) % n) + n) % n);

  const mark = async (s: FrameStatus) => {
    if (!frame) return;
    setPlaying(false);
    await onStatus(frame, s);
    if (advance && index < n - 1) go(1);
  };

  // Keep focus inside the dialog so keys reach it; restore focus on close.
  useEffect(() => {
    const prev = document.activeElement as HTMLElement | null;
    root.current?.focus();
    const overflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    return () => {
      document.body.style.overflow = overflow;
      prev?.focus();
    };
  }, []);

  useEffect(() => {
    if (!playing || n < 2) return;
    const t = window.setInterval(() => go(1), BLINK_MS);
    return () => window.clearInterval(t);
  }, [playing, n]);

  // Preload neighbours so blinking is flicker-free.
  useEffect(() => {
    if (n < 2) return;
    for (const d of PRELOAD) {
      const f = frames[(((index + d) % n) + n) % n];
      if (f) new Image().src = libraryApi.previewUrl(f.id);
    }
  }, [index, frames, n]);

  const onKey = (e: KeyboardEvent) => {
    if (e.altKey || e.ctrlKey || e.metaKey) return;
    switch (e.key) {
      case "ArrowLeft":
        setPlaying(false);
        go(-1);
        break;
      case "ArrowRight":
        setPlaying(false);
        go(1);
        break;
      case " ":
        setPlaying((p) => !p);
        break;
      case "a":
      case "A":
        void mark("accepted");
        break;
      case "x":
      case "X":
        void mark("rejected");
        break;
      case "u":
      case "U":
        void mark("pending");
        break;
      case "Escape":
        onClose();
        break;
      default:
        return;
    }
    e.preventDefault();
  };

  if (!frame) return null;
  const q = frame.quality;

  return (
    <div
      className="blink"
      role="dialog"
      aria-modal="true"
      aria-label="Blink viewer"
      tabIndex={-1}
      ref={root}
      onKeyDown={onKey}
    >
      <div className="blink-bar">
        <strong>
          {index + 1} / {n}
        </strong>
        <span className="small file" title={frame.path}>
          {basename(frame.path)}
        </span>
        <StatePill state={frame.status} />
        <span className="spacer" />
        <button className="ghost" onClick={onClose} aria-label="Close blink viewer (Esc)">
          ✕
        </button>
      </div>
      <div
        className="blink-stage"
        onTouchStart={(e) => {
          const t = e.touches[0];
          touch.current = { x: t.clientX, y: t.clientY };
        }}
        onTouchEnd={(e) => {
          const s = touch.current;
          touch.current = undefined;
          if (!s) return;
          const t = e.changedTouches[0];
          const dx = t.clientX - s.x;
          if (Math.abs(dx) > 50 && Math.abs(dx) > Math.abs(t.clientY - s.y)) {
            setPlaying(false);
            go(dx < 0 ? 1 : -1);
          }
        }}
      >
        <img
          src={src}
          alt={`Preview of frame ${frame.id}`}
          onLoad={() => {
            setLoaded(src);
            setFailed(undefined);
          }}
          onError={() => setFailed(src)}
          draggable={false}
        />
        {loaded !== src && failed !== src && <div className="blink-note">Loading preview…</div>}
        {failed === src && <div className="blink-note bad-text">Preview could not be rendered for this file.</div>}
      </div>
      <div className="blink-info small">
        {frame.kind} · {frame.exposure_s ?? "?"} s{frame.iso ? ` · ISO ${frame.iso}` : ""} · {dateTime(frame.utc)}
        {q &&
          ` · ${q.stars} stars · FWHM ${num(q.fwhm, 2)} · HFR ${num(q.hfr, 2)} · ecc ${num(q.eccentricity, 2)} · SNR ${num(q.snr, 1)}`}
        {frame.reject_reason && <span className="bad-text"> · {frame.reject_reason}</span>}
      </div>
      <div className="blink-controls">
        <button onClick={() => (setPlaying(false), go(-1))} aria-label="Previous frame (←)">
          ◀ Prev
        </button>
        <button onClick={() => setPlaying((p) => !p)} aria-pressed={playing} aria-label="Play or pause blink (Space)">
          {playing ? "❚❚ Pause" : "▶ Blink"}
        </button>
        <button onClick={() => (setPlaying(false), go(1))} aria-label="Next frame (→)">
          Next ▶
        </button>
        <button className="accept" onClick={() => void mark("accepted")} aria-label="Accept frame (A)">
          ✓ Accept
        </button>
        <button className="reject" onClick={() => void mark("rejected")} aria-label="Reject frame (X)">
          ✗ Reject
        </button>
        <label className="check small">
          <input type="checkbox" checked={advance} onChange={(e) => setAdvance(e.target.checked)} />
          Next after marking
        </label>
      </div>
      <p className="blink-help muted small">← → navigate · Space blink · A accept · X reject · U unmark · Esc close</p>
    </div>
  );
}
