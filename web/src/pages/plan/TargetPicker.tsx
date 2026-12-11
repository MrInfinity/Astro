import { useEffect, useState, type FormEvent } from "react";
import { ApiError, errorText, libraryApi, skyApi, type CatalogObject, type Target } from "../../api";
import { formatDec, formatRa, parseCoordinates } from "./coords";

export interface PlanTarget {
  label: string;
  ra_deg: number;
  dec_deg: number;
  /** Apparent size, arcminutes (from the catalog). */
  size_arcmin?: [number, number];
}

function objectLabel(o: CatalogObject): string {
  const main = o.messier ? `M ${o.messier} (${o.name})` : o.name;
  return o.common_names[0] ? `${main} — ${o.common_names[0]}` : main;
}

function objectKind(o: CatalogObject): string {
  return typeof o.kind === "string" ? o.kind.replace(/_/g, " ") : o.kind.other;
}

export function fromCatalog(o: CatalogObject): PlanTarget {
  return {
    label: objectLabel(o),
    ra_deg: o.position.ra_deg,
    dec_deg: o.position.dec_deg,
    size_arcmin: o.major_axis_arcmin ? [o.major_axis_arcmin, o.minor_axis_arcmin ?? o.major_axis_arcmin] : undefined,
  };
}

/** Catalog search, manual RA/Dec, or a library target with known coordinates. */
export function TargetPicker({ onPick }: { onPick: (t: PlanTarget) => void }) {
  const [q, setQ] = useState("");
  const [results, setResults] = useState<CatalogObject[]>([]);
  const [searching, setSearching] = useState(false);
  const [noCatalog, setNoCatalog] = useState<string>();
  const [searchError, setSearchError] = useState<string>();
  const [coords, setCoords] = useState("");
  const [name, setName] = useState("");
  const [library, setLibrary] = useState<Target[]>([]);
  const [picked, setPicked] = useState<string>();

  useEffect(() => {
    libraryApi.targets().then(
      (t) => setLibrary(t.filter((x) => x.ra_deg !== null && x.dec_deg !== null)),
      () => undefined,
    );
    // Probe the catalog once so a missing one is explained before the user types.
    skyApi.search("M 42", 1).catch((e) => {
      if (e instanceof ApiError && e.status === 503) setNoCatalog(e.message);
    });
  }, []);

  useEffect(() => {
    const term = q.trim();
    if (term.length < 2 || noCatalog || term === picked) {
      setResults([]);
      return;
    }
    let alive = true;
    const t = window.setTimeout(() => {
      setSearching(true);
      skyApi
        .search(term)
        .then(
          (r) => {
            if (!alive) return;
            setResults(r);
            setSearchError(undefined);
          },
          (e) => {
            if (!alive) return;
            if (e instanceof ApiError && e.status === 503) setNoCatalog(e.message);
            else setSearchError(errorText(e));
          },
        )
        .finally(() => alive && setSearching(false));
    }, 250);
    return () => {
      alive = false;
      window.clearTimeout(t);
    };
  }, [q, noCatalog, picked]);

  const parsed = parseCoordinates(coords);
  const submitCoords = (e: FormEvent) => {
    e.preventDefault();
    if (!parsed) return;
    onPick({ label: name.trim() || `${formatRa(parsed.ra_deg)} ${formatDec(parsed.dec_deg)}`, ...parsed });
  };

  return (
    <div className="target-picker">
      {!noCatalog ? (
        <div className="search">
          <label>
            Search the catalog
            <input
              type="search"
              value={q}
              onChange={(e) => setQ(e.target.value)}
              placeholder="M42, NGC 7000, Orion Nebula…"
              aria-controls="catalog-results"
              autoComplete="off"
            />
          </label>
          {searching && <span className="small muted">Searching…</span>}
          {searchError && <p className="small bad-text">{searchError}</p>}
          {results.length > 0 && (
            <ul id="catalog-results" className="results" aria-label="Catalog matches">
              {results.map((o) => (
                <li key={o.name}>
                  <button
                    onClick={() => {
                      onPick(fromCatalog(o));
                      setResults([]);
                      setQ(objectLabel(o));
                      setPicked(objectLabel(o));
                    }}
                  >
                    <strong>{objectLabel(o)}</strong>
                    <span className="small muted">
                      {" "}
                      {objectKind(o)}
                      {o.constellation && ` · ${o.constellation}`}
                      {o.v_mag != null && ` · V ${o.v_mag}`}
                      {o.major_axis_arcmin != null && ` · ${o.major_axis_arcmin}′`}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}
          {q.trim().length >= 2 && !searching && results.length === 0 && !searchError && (
            <p className="small muted">No matches — enter coordinates below.</p>
          )}
        </div>
      ) : (
        <p className="small muted">
          No object catalog is loaded on the server ({noCatalog}), so search is off. Enter coordinates instead — start
          astrod with <code>--catalog NGC.csv</code> (OpenNGC) to search by name.
        </p>
      )}

      <form className="row" onSubmit={submitCoords}>
        <label className="grow">
          RA Dec (J2000)
          <input
            value={coords}
            onChange={(e) => setCoords(e.target.value)}
            placeholder="05h35m17s -05°23′28″  or  83.82 -5.39"
            spellCheck={false}
            aria-invalid={coords.trim() !== "" && !parsed}
          />
        </label>
        <label>
          Name
          <input value={name} onChange={(e) => setName(e.target.value)} placeholder="optional" />
        </label>
        <button type="submit" disabled={!parsed}>
          Use
        </button>
      </form>
      {coords.trim() !== "" && (
        <p className="small muted">
          {parsed
            ? `RA ${formatRa(parsed.ra_deg)} (${parsed.ra_deg.toFixed(3)}°), Dec ${formatDec(parsed.dec_deg)}`
            : "Not understood: give RA as h m s (or decimal degrees) then Dec as ° ′ ″."}
        </p>
      )}

      {library.length > 0 && (
        <div className="chips" aria-label="Library targets">
          <span className="small muted">From the library:</span>
          {library.map((t) => (
            <button
              key={t.id}
              className="chip"
              onClick={() => onPick({ label: t.name, ra_deg: t.ra_deg!, dec_deg: t.dec_deg! })}
            >
              {t.name}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
