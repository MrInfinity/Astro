import { useEffect, useState, type FormEvent } from "react";
import { formatHorizon, parseHorizon, type SavedSite } from "../../sites";

interface Draft {
  name: string;
  lat: string;
  lon: string;
  elevation: string;
  horizon: string;
}

function toDraft(s: SavedSite): Draft {
  return {
    name: s.name,
    lat: String(s.lat_deg),
    lon: String(s.lon_deg),
    elevation: String(s.elevation_m),
    horizon: formatHorizon(s.horizon),
  };
}

/** Pick, add, edit and delete observing sites (stored in this browser). */
export function SiteEditor({
  sites,
  current,
  onSelect,
  onSave,
  onDelete,
}: {
  sites: SavedSite[];
  current: SavedSite;
  onSelect: (name: string) => void;
  onSave: (site: SavedSite, previousName?: string) => void;
  onDelete: (name: string) => void;
}) {
  const unsaved = !sites.some((s) => s.name === current.name);
  const [editing, setEditing] = useState(unsaved);
  const [isNew, setIsNew] = useState(unsaved);
  const [draft, setDraft] = useState<Draft>(() => toDraft(current));
  const [note, setNote] = useState<string>();

  useEffect(() => {
    if (!editing) setDraft(toDraft(current));
  }, [current, editing]);

  const set = (k: keyof Draft, v: string) => setDraft((d) => ({ ...d, [k]: v }));
  const lat = Number(draft.lat);
  const lon = Number(draft.lon);
  const elev = Number(draft.elevation || 0);
  const horizon = parseHorizon(draft.horizon);
  const nameTaken = draft.name.trim() !== "" && sites.some((s) => s.name === draft.name.trim()) && (isNew || draft.name.trim() !== current.name);
  const valid =
    draft.name.trim() !== "" &&
    !nameTaken &&
    draft.lat.trim() !== "" &&
    draft.lon.trim() !== "" &&
    Number.isFinite(lat) &&
    Math.abs(lat) <= 90 &&
    Number.isFinite(lon) &&
    Math.abs(lon) <= 180 &&
    Number.isFinite(elev) &&
    horizon.errors.length === 0;

  const save = (e: FormEvent) => {
    e.preventDefault();
    if (!valid) return;
    onSave(
      { name: draft.name.trim(), lat_deg: lat, lon_deg: lon, elevation_m: elev, horizon: horizon.points },
      isNew ? undefined : current.name,
    );
    setEditing(false);
    setIsNew(false);
  };

  const locate = () => {
    if (!navigator.geolocation) return setNote("Location is not available in this browser.");
    setNote("Locating…");
    navigator.geolocation.getCurrentPosition(
      (p) => {
        setDraft((d) => ({
          ...d,
          lat: p.coords.latitude.toFixed(4),
          lon: p.coords.longitude.toFixed(4),
          elevation: p.coords.altitude != null ? String(Math.round(p.coords.altitude)) : d.elevation,
        }));
        setNote(undefined);
      },
      (err) =>
        setNote(`Could not get the location (${err.message}). Browsers only allow it over HTTPS or on localhost.`),
      { timeout: 15000 },
    );
  };

  if (!editing)
    return (
      <div className="row site-pick">
        <label>
          Site
          <select value={current.name} onChange={(e) => onSelect(e.target.value)}>
            {sites.map((s) => (
              <option key={s.name}>{s.name}</option>
            ))}
          </select>
        </label>
        <span className="small muted site-coords">
          {current.lat_deg.toFixed(3)}°, {current.lon_deg.toFixed(3)}° E, {current.elevation_m} m
          {current.horizon.length > 0 && ` · horizon ${current.horizon.length} pts`}
        </span>
        <button className="ghost" onClick={() => (setEditing(true), setIsNew(false))}>
          Edit
        </button>
        <button
          className="ghost"
          onClick={() => {
            setDraft({ name: "", lat: draft.lat, lon: draft.lon, elevation: draft.elevation, horizon: "" });
            setIsNew(true);
            setEditing(true);
          }}
        >
          New site
        </button>
      </div>
    );

  return (
    <form className="site-editor" onSubmit={save}>
      <div className="row">
        <label>
          Name
          <input value={draft.name} onChange={(e) => set("name", e.target.value)} required placeholder="Backyard" />
        </label>
        <label>
          Latitude (° N)
          <input inputMode="decimal" value={draft.lat} onChange={(e) => set("lat", e.target.value)} required />
        </label>
        <label>
          Longitude (° E, west negative)
          <input inputMode="decimal" value={draft.lon} onChange={(e) => set("lon", e.target.value)} required />
        </label>
        <label>
          Elevation (m)
          <input inputMode="decimal" value={draft.elevation} onChange={(e) => set("elevation", e.target.value)} />
        </label>
        <button type="button" className="ghost" onClick={locate}>
          Use my location
        </button>
      </div>
      <label>
        Horizon profile (optional): one “azimuth altitude” pair per line, degrees, azimuth from North through East
        <textarea
          rows={4}
          value={draft.horizon}
          onChange={(e) => set("horizon", e.target.value)}
          placeholder={"0 15\n90 25\n180 10\n270 30"}
          spellCheck={false}
        />
      </label>
      {horizon.errors.length > 0 && (
        <p className="small bad-text">Horizon lines {horizon.errors.join(", ")} are not “azimuth altitude”.</p>
      )}
      {nameTaken && <p className="small bad-text">A site with this name already exists.</p>}
      {note && <p className="small muted">{note}</p>}
      <div className="row">
        <button className="primary" type="submit" disabled={!valid}>
          Save site
        </button>
        {sites.length > 0 && (
          <button type="button" onClick={() => (setEditing(false), setDraft(toDraft(current)), setIsNew(false))}>
            Cancel
          </button>
        )}
        {!isNew && sites.some((s) => s.name === current.name) && (
          <button
            type="button"
            className="reject"
            onClick={() => {
              if (confirm(`Delete site “${current.name}” from this browser?`)) {
                onDelete(current.name);
                setEditing(false);
              }
            }}
          >
            Delete
          </button>
        )}
      </div>
      {sites.length === 0 && (
        <p className="small muted">Enter your observing site and save it; sites are stored in this browser.</p>
      )}
    </form>
  );
}
