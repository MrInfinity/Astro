import { useEffect, useMemo, useState } from "react";
import { errorText, skyApi, type Darkness, type NightTwilight, type NightVisibility, type Site } from "../../api";
import { Empty, Facts, Loading } from "../../components";
import { clock, hours, localDate, num, pct } from "../../format";
import {
  EXAMPLE_SITE,
  loadCurrentSiteName,
  loadGear,
  loadSites,
  saveCurrentSiteName,
  saveGear,
  saveSites,
  type Gear,
  type SavedSite,
} from "../../sites";
import { AltitudeChart } from "./AltitudeChart";
import { formatDec, formatRa } from "./coords";
import { ExposurePlanner } from "./ExposurePlanner";
import { GearPanel } from "./GearPanel";
import { SiteEditor } from "./SiteEditor";
import { useWidth } from "./sky";
import { TargetPicker, type PlanTarget } from "./TargetPicker";
import { TwilightBar } from "./TwilightBar";

const TARGET_KEY = "plan.target";
const OPTS_KEY = "plan.visibility";

interface VisOptions {
  minAlt: number;
  darkness: "astronomical" | "nautical" | "civil";
  moonSep: number | "";
}

function loadJson<T>(key: string, fallback: T): T {
  try {
    const v = localStorage.getItem(key);
    return v ? { ...fallback, ...(JSON.parse(v) as T) } : fallback;
  } catch {
    return fallback;
  }
}

function addDays(date: string, d: number): string {
  const [y, m, day] = date.split("-").map(Number);
  return localDate(new Date(y, m - 1, day + d));
}

function siteOf(s: SavedSite): Site {
  return { lat_deg: s.lat_deg, lon_deg: s.lon_deg, elevation_m: s.elevation_m, horizon: s.horizon };
}

export function PlanPage() {
  const [sites, setSites] = useState<SavedSite[]>(loadSites);
  const [siteName, setSiteName] = useState<string | null>(loadCurrentSiteName);
  const [date, setDate] = useState(() => {
    // Before noon, "tonight" is still last night's session.
    const now = new Date();
    return now.getHours() < 12 ? addDays(localDate(now), -1) : localDate(now);
  });
  const [night, setNight] = useState<NightTwilight>();
  const [nightError, setNightError] = useState<string>();
  const [target, setTarget] = useState<PlanTarget | undefined>(() => {
    const t = loadJson<PlanTarget | null>(TARGET_KEY, null);
    return t && Number.isFinite(t.ra_deg) ? t : undefined;
  });
  const [opts, setOpts] = useState<VisOptions>(() =>
    loadJson<VisOptions>(OPTS_KEY, { minAlt: 30, darkness: "astronomical", moonSep: "" }),
  );
  const [vis, setVis] = useState<NightVisibility>();
  const [visError, setVisError] = useState<string>();
  const [visLoading, setVisLoading] = useState(false);
  const [gear, setGear] = useState<Gear>(loadGear);
  const [chartRef, chartWidth] = useWidth<HTMLDivElement>();

  const site = sites.find((s) => s.name === siteName) ?? sites[0] ?? EXAMPLE_SITE;
  const siteKey = JSON.stringify(siteOf(site));

  useEffect(() => saveGear(gear), [gear]);
  useEffect(() => localStorage.setItem(OPTS_KEY, JSON.stringify(opts)), [opts]);
  useEffect(() => {
    if (target) localStorage.setItem(TARGET_KEY, JSON.stringify(target));
  }, [target]);

  useEffect(() => {
    let alive = true;
    setNightError(undefined);
    skyApi.night(JSON.parse(siteKey) as Site, date).then(
      (n) => alive && setNight(n),
      (e) => alive && setNightError(errorText(e)),
    );
    return () => {
      alive = false;
    };
  }, [siteKey, date]);

  // Visibility of the target. Without one, older servers (no `moon` in /sky/night) get the
  // celestial pole's visibility just for the Moon's track.
  const needPole = !target && !!night && !night.moon;
  const visTarget = useMemo(
    () =>
      target
        ? { ra_deg: target.ra_deg, dec_deg: target.dec_deg }
        : needPole
          ? { ra_deg: 0, dec_deg: (JSON.parse(siteKey) as Site).lat_deg >= 0 ? 89 : -89 }
          : null,
    [target, siteKey, needPole],
  );
  useEffect(() => {
    if (!visTarget) {
      setVis(undefined);
      return;
    }
    let alive = true;
    setVisLoading(true);
    setVisError(undefined);
    const darkness: Darkness = { kind: opts.darkness };
    skyApi
      .visibility(JSON.parse(siteKey) as Site, date, visTarget, {
        min_altitude_deg: opts.minAlt,
        darkness,
        moon_min_separation_deg: opts.moonSep === "" ? null : opts.moonSep,
      })
      .then(
        (r) => alive && setVis(r.visibility),
        (e) => {
          if (!alive) return;
          setVis(undefined);
          setVisError(errorText(e));
        },
      )
      .finally(() => alive && setVisLoading(false));
    return () => {
      alive = false;
    };
  }, [siteKey, date, visTarget, opts]);

  const saveSite = (s: SavedSite, previous?: string) => {
    const next = [...sites.filter((x) => x.name !== s.name && x.name !== previous), s].sort((a, b) =>
      a.name.localeCompare(b.name),
    );
    setSites(next);
    saveSites(next);
    setSiteName(s.name);
    saveCurrentSiteName(s.name);
  };
  const deleteSite = (name: string) => {
    const next = sites.filter((x) => x.name !== name);
    setSites(next);
    saveSites(next);
    setSiteName(next[0]?.name ?? null);
  };
  const selectSite = (name: string) => {
    setSiteName(name);
    saveCurrentSiteName(name);
  };

  const targetVis = target ? vis : undefined;

  return (
    <main>
      <section className="card wide">
        <h2>Site and night</h2>
        <SiteEditor sites={sites} current={site} onSelect={selectSite} onSave={saveSite} onDelete={deleteSite} />
        {sites.length === 0 && (
          <p className="small warn-text">Showing an example site at 50° N 10° E until you save your own.</p>
        )}
        <div className="row">
          <button className="ghost" onClick={() => setDate((d) => addDays(d, -1))} aria-label="Previous night">
            ◀
          </button>
          <label>
            Evening of
            <input type="date" value={date} onChange={(e) => e.target.value && setDate(e.target.value)} />
          </label>
          <button className="ghost" onClick={() => setDate((d) => addDays(d, 1))} aria-label="Next night">
            ▶
          </button>
          <button className="ghost" onClick={() => setDate(localDate())}>
            Today
          </button>
        </div>
        {nightError && <p className="small bad-text">{nightError}</p>}
        {!night && !nightError && <Loading what="Computing twilight" />}
        {night && <TwilightBar night={night} moon={vis?.moon} samples={vis?.samples} />}
        <p className="small muted">Times are in this device’s time zone ({Intl.DateTimeFormat().resolvedOptions().timeZone}).</p>
      </section>

      <section className="card wide">
        <h2>Target{target && `: ${target.label}`}</h2>
        <TargetPicker onPick={setTarget} />
        <div className="row">
          <label>
            Min. altitude (°)
            <input
              type="number"
              min={0}
              max={89}
              value={opts.minAlt}
              onChange={(e) => Number.isFinite(e.target.valueAsNumber) && setOpts({ ...opts, minAlt: e.target.valueAsNumber })}
            />
          </label>
          <label>
            Dark means
            <select
              value={opts.darkness}
              onChange={(e) => setOpts({ ...opts, darkness: e.target.value as VisOptions["darkness"] })}
            >
              <option value="astronomical">Astronomical (Sun &lt; −18°)</option>
              <option value="nautical">Nautical (Sun &lt; −12°)</option>
              <option value="civil">Civil (Sun &lt; −6°)</option>
            </select>
          </label>
          <label>
            Min. Moon distance (°)
            <input
              type="number"
              min={0}
              max={180}
              placeholder="ignore"
              value={opts.moonSep}
              onChange={(e) =>
                setOpts({ ...opts, moonSep: Number.isFinite(e.target.valueAsNumber) ? e.target.valueAsNumber : "" })
              }
            />
          </label>
        </div>
        {!target && (
          <Empty title="Pick a target">
            Search the catalog or type coordinates to see its altitude tonight, the dark imaging windows and the Moon.
          </Empty>
        )}
        {target && visError && <p className="small bad-text">{visError}</p>}
        <div ref={chartRef} className="chart-box">
          {target && !targetVis && visLoading && <Loading what="Computing visibility" />}
          {targetVis && <AltitudeChart vis={targetVis} width={chartWidth} label={target!.label} />}
        </div>
        {targetVis && target && <VisibilitySummary vis={targetVis} target={target} />}
      </section>

      <section className="card">
        <h2>Gear and field of view</h2>
        <GearPanel gear={gear} onChange={setGear} objectSize={target?.size_arcmin} objectLabel={target?.label} />
      </section>

      <section className="card">
        <h2>Sub-exposure</h2>
        <ExposurePlanner gear={gear} imagingHours={targetVis?.imaging_hours} />
      </section>
    </main>
  );
}

function VisibilitySummary({ vis, target }: { vis: NightVisibility; target: PlanTarget }) {
  const t = vis.transit;
  return (
    <div className="vis-summary">
      <Facts
        items={[
          ["Imageable", <strong key="h">{hours(vis.imaging_hours)}</strong>],
          ["Above limit while dark", hours(vis.hours_above_limit_in_darkness)],
          ["Transit", t ? `${clock(t.time)} at ${num(t.alt_deg, 0)}°${t.in_darkness ? "" : " (in daylight)"}` : "–"],
          ["Highest while dark", vis.max_alt_in_darkness_deg !== null ? `${num(vis.max_alt_in_darkness_deg, 0)}°` : "–"],
          ["Moon", `${pct(vis.moon.illuminated_fraction)} lit, ${num(vis.moon.min_separation_deg, 0)}–${num(vis.moon.max_separation_deg, 0)}° away`],
          ["Position (J2000)", `${formatRa(target.ra_deg)} ${formatDec(target.dec_deg)}`],
        ]}
      />
      {vis.imaging_windows.length > 0 ? (
        <ul className="windows small">
          {vis.imaging_windows.map((w) => (
            <li key={w.start}>
              <strong>
                {clock(w.start)}–{clock(w.end)}
              </strong>{" "}
              ({hours(w.hours)}) · up to {num(w.max_alt_deg, 0)}° · Moon up {pct(w.moon_up_fraction)} of it, ≥
              {num(w.min_moon_separation_deg, 0)}° away
            </li>
          ))}
        </ul>
      ) : (
        <p className="small warn-text">
          No imaging window: the target does not clear the minimum altitude / horizon while it is dark
          {vis.options.moon_min_separation_deg != null ? " and far enough from the Moon" : ""}.
        </p>
      )}
    </div>
  );
}
