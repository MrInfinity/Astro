import { useEffect, useState, type FormEvent } from "react";
import { errorText } from "../../api";
import { Facts } from "../../components";
import { num } from "../../format";
import { NumField } from "./EditorFields";
import { sequenceApi, type BahtinovResult, type Roi } from "./types";

const BOX = 200;
const GOOD_PX = 0.5;
const SCALE_PX = 6; // full bar width = ±6 px

function centred(w: number, h: number): Roi {
  return {
    x: Math.max(0, Math.round(w / 2 - BOX / 2)),
    y: Math.max(0, Math.round(h / 2 - BOX / 2)),
    width: Math.min(BOX, w),
    height: Math.min(BOX, h),
  };
}

/**
 * Bahtinov-mask focus check on a saved frame. Put a bright star with the mask's spikes in the
 * box (default: 200×200 around the image centre).
 */
export function BahtinovPanel({ lastPath, imageSize }: { lastPath?: string; imageSize?: [number, number] }) {
  const [path, setPath] = useState(lastPath ?? "");
  const [follow, setFollow] = useState(true);
  const [size, setSize] = useState<[number, number]>(imageSize ?? [6000, 4000]);
  const [roi, setRoi] = useState<Roi>(() => centred(...(imageSize ?? [6000, 4000])));
  const [result, setResult] = useState<BahtinovResult>();
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [history, setHistory] = useState<number[]>([]);

  useEffect(() => {
    if (follow && lastPath) setPath(lastPath);
  }, [lastPath, follow]);
  useEffect(() => {
    if (imageSize && (imageSize[0] !== size[0] || imageSize[1] !== size[1])) {
      setSize(imageSize);
      setRoi(centred(...imageSize));
    }
  }, [imageSize?.[0], imageSize?.[1]]);

  const run = async (e?: FormEvent) => {
    e?.preventDefault();
    if (!path.trim()) return;
    setBusy(true);
    setError(undefined);
    try {
      const r = await sequenceApi.bahtinov(path.trim(), roi);
      setResult(r);
      setHistory((h) => [...h, r.offset_px].slice(-12));
    } catch (err) {
      setResult(undefined);
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  const setR = (k: keyof Roi, v: number) => setRoi((r) => ({ ...r, [k]: Math.max(0, Math.round(v)) }));
  const off = result?.offset_px ?? 0;
  const pos = Math.max(-1, Math.min(1, off / SCALE_PX));
  const good = result && result.focus_error_px <= GOOD_PX;

  return (
    <form onSubmit={run} className="bahtinov">
      <label>
        Frame
        <input
          value={path}
          onChange={(e) => {
            setPath(e.target.value);
            setFollow(false);
          }}
          placeholder="path of a frame on the astrod machine"
          spellCheck={false}
        />
      </label>
      <label className="check">
        <input type="checkbox" checked={follow} onChange={(e) => setFollow(e.target.checked)} />
        Use the latest captured frame
      </label>
      <div className="row">
        <NumField label="Box x" value={roi.x} onChange={(v) => setR("x", v)} min={0} />
        <NumField label="y" value={roi.y} onChange={(v) => setR("y", v)} min={0} />
        <NumField label="Width" value={roi.width} onChange={(v) => setR("width", v)} min={16} />
        <NumField label="Height" value={roi.height} onChange={(v) => setR("height", v)} min={16} />
      </div>
      <div className="row">
        <NumField label="Image width" value={size[0]} onChange={(v) => setSize([v, size[1]])} min={1} />
        <NumField label="Image height" value={size[1]} onChange={(v) => setSize([size[0], v])} min={1} />
        <button type="button" className="ghost" onClick={() => setRoi(centred(size[0], size[1]))}>
          Centre box
        </button>
        <button type="submit" className="primary" disabled={busy || !path.trim()}>
          {busy ? "Measuring…" : "Measure focus"}
        </button>
      </div>
      {error && (
        <p className="small bad-text" role="alert">
          {error}
          {/outside the image/.test(error) && " — check the image size above and press “Centre box”."}
        </p>
      )}
      {result && (
        <div className="bahtinov-result" aria-live="polite">
          <div className={`focus-verdict ${good ? "ok-text" : "warn-text"}`}>
            {good ? "In focus" : `Focus error ${num(result.focus_error_px, 2)} px`}
          </div>
          <div className="focus-bar" role="img" aria-label={`Central spike offset ${num(off, 2)} pixels`}>
            <div className="focus-good" style={{ width: `${(GOOD_PX / SCALE_PX) * 50}%`, left: `${50 - (GOOD_PX / SCALE_PX) * 25}%` }} />
            <div className="focus-zero" />
            <div className={`focus-mark ${good ? "good" : ""}`} style={{ left: `${50 + pos * 50}%` }} />
          </div>
          <div className="focus-scale small muted">
            <span>−{SCALE_PX} px</span>
            <span>0</span>
            <span>+{SCALE_PX} px</span>
          </div>
          <Facts
            items={[
              ["Offset (signed)", `${num(off, 2)} px`],
              ["Spike angles", result.angles_deg.map((a) => `${num(a, 1)}°`).join(" / ")],
              ["Crossing at", `${num(result.intersection[0], 0)}, ${num(result.intersection[1], 0)}`],
            ]}
          />
          {history.length > 1 && (
            <p className="small muted">
              Last measurements: {history.map((h) => num(h, 2)).join(" → ")} px. Turn the focuser the way that shrinks
              the offset.
            </p>
          )}
        </div>
      )}
    </form>
  );
}
