// Editor for the acquisition card (`AcquisitionCard`).
import type { AcquisitionCard, LightGroup } from "../../api";
import { duration } from "../../format";
import { formatDec, formatRa, parseDec, parseRa } from "../plan/coords";
import { useState } from "react";

function opt(v: string): string | null {
  return v.trim() ? v.trim() : null;
}

function numOrNull(v: string): number | null {
  const n = Number(v);
  return v.trim() !== "" && Number.isFinite(n) ? n : null;
}

/** Comma/line separated list. */
function list(v: string): string[] {
  return v
    .split(/[\n,]/)
    .map((x) => x.trim())
    .filter(Boolean);
}

export function totalIntegration(lights: LightGroup[]): number {
  return lights.reduce((a, l) => a + (l.count || 0) * (l.exposure_s || 0), 0);
}

function CoordField({ label, value, onChange, ra }: { label: string; value: number | null | undefined; onChange: (v: number | null) => void; ra: boolean }) {
  const fmt = (v: number | null | undefined) => (v == null ? "" : ra ? formatRa(v) : formatDec(v));
  const [text, setText] = useState(fmt(value));
  const parsed = text.trim() ? (ra ? parseRa(text) : parseDec(text)) : null;
  return (
    <label>
      {label}
      <input
        value={text}
        spellCheck={false}
        aria-invalid={text.trim() !== "" && parsed === null}
        onChange={(e) => setText(e.target.value)}
        onBlur={() => {
          onChange(parsed);
          if (parsed !== null) setText(fmt(parsed));
        }}
        placeholder={ra ? "05h35m17s" : "−05°23′28″"}
      />
    </label>
  );
}

export function CardEditor({ card, onChange }: { card: AcquisitionCard; onChange: (c: AcquisitionCard) => void }) {
  const set = (patch: Partial<AcquisitionCard>) => onChange({ ...card, ...patch });
  const gear = (k: keyof AcquisitionCard["gear"], v: string) =>
    set({ gear: { ...card.gear, [k]: k === "other" ? list(v) : opt(v) } });
  const setLight = (i: number, patch: Partial<LightGroup>) =>
    set({ lights: card.lights.map((l, j) => (j === i ? { ...l, ...patch } : l)) });
  const total = totalIntegration(card.lights);

  return (
    <div className="card-editor">
      <div className="row">
        <label className="grow">
          Title
          <input value={card.title} onChange={(e) => set({ title: e.target.value })} placeholder="The Orion Nebula" />
        </label>
        <label>
          Target
          <input value={card.target} onChange={(e) => set({ target: e.target.value })} placeholder="M 42" />
        </label>
        <CoordField key={`ra${card.ra_deg}`} label="RA (J2000)" value={card.ra_deg} ra onChange={(v) => set({ ra_deg: v })} />
        <CoordField key={`dec${card.dec_deg}`} label="Dec (J2000)" value={card.dec_deg} ra={false} onChange={(v) => set({ dec_deg: v })} />
      </div>

      <fieldset>
        <legend>Gear</legend>
        <div className="row">
          {(["camera", "telescope", "mount", "filter", "guiding"] as const).map((k) => (
            <label key={k} className="grow">
              {k[0].toUpperCase() + k.slice(1)}
              <input value={card.gear[k] ?? ""} onChange={(e) => gear(k, e.target.value)} />
            </label>
          ))}
          <label className="grow">
            Other (comma separated)
            <input value={card.gear.other.join(", ")} onChange={(e) => gear("other", e.target.value)} />
          </label>
        </div>
      </fieldset>

      <fieldset>
        <legend>
          Lights · total {duration(total)} ({card.lights.reduce((a, l) => a + (l.count || 0), 0)} frames)
        </legend>
        {card.lights.map((l, i) => (
          <div className="row light-row" key={i}>
            <label>
              Frames
              <input type="number" min={0} value={l.count} onChange={(e) => setLight(i, { count: Math.max(0, Math.round(e.target.valueAsNumber || 0)) })} />
            </label>
            <label>
              Exposure (s)
              <input type="number" min={0} step="any" value={l.exposure_s} onChange={(e) => setLight(i, { exposure_s: e.target.valueAsNumber || 0 })} />
            </label>
            <label>
              Filter
              <input value={l.filter ?? ""} onChange={(e) => setLight(i, { filter: opt(e.target.value) })} />
            </label>
            <label>
              Gain / ISO
              <input value={l.gain ?? ""} placeholder="ISO 800" onChange={(e) => setLight(i, { gain: opt(e.target.value) })} />
            </label>
            <button className="ghost small-btn" onClick={() => set({ lights: card.lights.filter((_, j) => j !== i) })} aria-label="Remove group">
              ✕
            </button>
          </div>
        ))}
        <button className="ghost small-btn" onClick={() => set({ lights: [...card.lights, { count: 1, exposure_s: 60 }] })}>
          + Add a group
        </button>
      </fieldset>

      <div className="row">
        <label className="grow">
          Nights (YYYY-MM-DD, comma separated)
          <input value={card.dates.join(", ")} onChange={(e) => set({ dates: list(e.target.value) })} />
        </label>
        <label>
          Site
          <input value={card.site ?? ""} onChange={(e) => set({ site: opt(e.target.value) })} />
        </label>
        <label>
          Bortle
          <input
            type="number"
            min={1}
            max={9}
            value={card.bortle ?? ""}
            onChange={(e) => set({ bortle: numOrNull(e.target.value) })}
          />
        </label>
        <label>
          Guiding RMS (″)
          <input
            type="number"
            min={0}
            step={0.01}
            value={card.guide_rms_arcsec ?? ""}
            onChange={(e) => set({ guide_rms_arcsec: numOrNull(e.target.value) })}
          />
        </label>
      </div>
      <label>
        Processing (one step per line)
        <textarea rows={4} value={card.processing.join("\n")} onChange={(e) => set({ processing: e.target.value.split("\n") })} />
      </label>
      <div className="row">
        <label className="grow">
          Author
          <input value={card.author ?? ""} onChange={(e) => set({ author: opt(e.target.value) })} />
        </label>
        <label className="grow">
          Notes
          <input value={card.notes ?? ""} onChange={(e) => set({ notes: opt(e.target.value) })} />
        </label>
      </div>
    </div>
  );
}
