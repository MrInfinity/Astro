import { isStackResult, type LibraryStack, type Master } from "../../api";
import { Empty } from "../../components";
import { basename, dateTime, duration, num } from "../../format";

export function MastersList({ masters, cameras }: { masters: Master[]; cameras: Set<string> }) {
  const shown = cameras.size ? masters.filter((m) => cameras.has(m.camera)) : masters;
  if (shown.length === 0)
    return (
      <Empty title="No masters yet">
        Masters are built and registered automatically the first time a stack uses raw darks, flats or bias.
      </Empty>
    );
  return (
    <div className="table-wrap">
      <table className="data">
        <thead>
          <tr>
            <th>Kind</th>
            <th>Camera</th>
            <th className="num">ISO</th>
            <th className="num">Exp.</th>
            <th className="num">Temp</th>
            <th className="num">Frames</th>
            <th>Created</th>
            <th>File</th>
          </tr>
        </thead>
        <tbody>
          {shown.map((m) => (
            <tr key={m.id}>
              <td>{m.kind}</td>
              <td>{m.camera}</td>
              <td className="num">{m.iso ?? "–"}</td>
              <td className="num">{m.exposure_s !== null ? `${m.exposure_s} s` : "–"}</td>
              <td className="num">{m.temp_c !== null ? `${num(m.temp_c, 0)} °C` : "–"}</td>
              <td className="num">{m.n_frames}</td>
              <td>{dateTime(m.created_utc)}</td>
              <td className="file" title={m.path}>
                {basename(m.path)}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function StacksList({ stacks }: { stacks: LibraryStack[] }) {
  if (stacks.length === 0)
    return (
      <Empty title="No stacks for this target">
        Run one from the <a href="#/stack">Stack</a> page; finished stacks are listed here.
      </Empty>
    );
  return (
    <ul className="stacks">
      {stacks.map((s) => {
        const r = isStackResult(s.stats_json) ? s.stats_json : undefined;
        return (
          <li key={s.id}>
            <div>
              <strong>{dateTime(s.created_utc)}</strong> — {s.n_frames} frames, {duration(s.total_exposure_s)}
              {r && (
                <span className="muted">
                  {" "}
                  · {r.quality.stars} stars · FWHM {num(r.quality.fwhm, 2)} px
                  {r.drizzle && ` · drizzle ${r.drizzle.scale}×`}
                </span>
              )}
            </div>
            <div className="small path muted" title={s.path}>
              {s.path}
            </div>
          </li>
        );
      })}
    </ul>
  );
}
