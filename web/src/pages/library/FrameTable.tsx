import type { LibraryFrame } from "../../api";
import { StatePill } from "../../components";
import { basename, clock, num } from "../../format";

export type SortKey =
  | "time"
  | "kind"
  | "exposure"
  | "stars"
  | "fwhm"
  | "hfr"
  | "eccentricity"
  | "background"
  | "snr"
  | "status";

export interface Sort {
  key: SortKey;
  desc: boolean;
}

const STATUS_ORDER = { pending: 0, accepted: 1, rejected: 2 };

function sortValue(f: LibraryFrame, k: SortKey): number | string {
  const q = f.quality;
  switch (k) {
    case "time":
      return f.utc ?? f.local ?? `${f.night}#${String(f.id).padStart(9, "0")}`;
    case "kind":
      return f.kind;
    case "exposure":
      return f.exposure_s ?? -1;
    case "status":
      return STATUS_ORDER[f.status];
    case "stars":
      return q?.stars ?? -1;
    default:
      return q ? q[k] : Number.POSITIVE_INFINITY;
  }
}

export function sortFrames(frames: LibraryFrame[], s: Sort): LibraryFrame[] {
  const dir = s.desc ? -1 : 1;
  return [...frames].sort((a, b) => {
    const va = sortValue(a, s.key);
    const vb = sortValue(b, s.key);
    const c = va < vb ? -1 : va > vb ? 1 : a.id - b.id;
    return c * dir;
  });
}

const COLUMNS: { key: SortKey; label: string; title?: string; num?: boolean }[] = [
  { key: "time", label: "Time" },
  { key: "kind", label: "Kind" },
  { key: "exposure", label: "Exp.", num: true, title: "Exposure, s" },
  { key: "stars", label: "Stars", num: true },
  { key: "fwhm", label: "FWHM", num: true, title: "Median FWHM, px" },
  { key: "hfr", label: "HFR", num: true, title: "Half-flux radius, px" },
  { key: "eccentricity", label: "Ecc.", num: true, title: "Eccentricity (0 = round)" },
  { key: "background", label: "Bkg", num: true, title: "Median background" },
  { key: "snr", label: "SNR", num: true },
  { key: "status", label: "Status" },
];

export function FrameTable({
  frames,
  sort,
  onSort,
  selected,
  onSelected,
  onOpen,
  current,
}: {
  frames: LibraryFrame[];
  sort: Sort;
  onSort: (s: Sort) => void;
  selected: Set<number>;
  onSelected: (s: Set<number>) => void;
  onOpen: (index: number) => void;
  current?: number;
}) {
  const allSelected = frames.length > 0 && frames.every((f) => selected.has(f.id));
  const toggle = (id: number) => {
    const n = new Set(selected);
    if (!n.delete(id)) n.add(id);
    onSelected(n);
  };
  const bkgDigits = frames.some((f) => (f.quality?.background ?? 0) > 10) ? 0 : 4;

  return (
    <div className="table-wrap">
      <table className="data frames">
        <thead>
          <tr>
            <th>
              <input
                type="checkbox"
                aria-label="Select all shown frames"
                checked={allSelected}
                onChange={() => onSelected(allSelected ? new Set() : new Set(frames.map((f) => f.id)))}
              />
            </th>
            {COLUMNS.map((c) => (
              <th
                key={c.key}
                className={c.num ? "num" : undefined}
                aria-sort={sort.key === c.key ? (sort.desc ? "descending" : "ascending") : undefined}
              >
                <button
                  className="sort"
                  title={c.title}
                  onClick={() => onSort({ key: c.key, desc: sort.key === c.key ? !sort.desc : false })}
                >
                  {c.label}
                  {sort.key === c.key ? (sort.desc ? " ▼" : " ▲") : ""}
                </button>
              </th>
            ))}
            <th>File</th>
          </tr>
        </thead>
        <tbody>
          {frames.map((f, i) => {
            const q = f.quality;
            return (
              <tr
                key={f.id}
                className={`${f.status} ${current === f.id ? "current" : ""}`}
                onClick={() => onOpen(i)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") onOpen(i);
                }}
                tabIndex={0}
                aria-label={`Frame ${f.id}, open in blink viewer`}
              >
                <td onClick={(e) => e.stopPropagation()}>
                  <input
                    type="checkbox"
                    aria-label={`Select frame ${f.id}`}
                    checked={selected.has(f.id)}
                    onChange={() => toggle(f.id)}
                  />
                </td>
                <td title={f.utc ? `${f.utc} UTC` : f.night}>{f.utc ? clock(f.utc) : f.night}</td>
                <td>{f.kind}</td>
                <td className="num">{num(f.exposure_s, f.exposure_s !== null && f.exposure_s < 1 ? 3 : 0)}</td>
                <td className="num">{q?.stars ?? "–"}</td>
                <td className="num">{num(q?.fwhm, 2)}</td>
                <td className="num">{num(q?.hfr, 2)}</td>
                <td className="num">{num(q?.eccentricity, 2)}</td>
                <td className="num">{num(q?.background, bkgDigits)}</td>
                <td className="num">{num(q?.snr, 1)}</td>
                <td title={f.reject_reason ?? undefined}>
                  <StatePill state={f.status} />
                </td>
                <td className="file" title={f.archived_path ? `${f.path}\narchived: ${f.archived_path}` : f.path}>
                  {f.archived_path && <span className="pill small-pill archived">archived</span>}{" "}
                  {basename(f.path)}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
