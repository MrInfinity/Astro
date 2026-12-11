import type { Session, Target } from "../../api";
import { hhmm } from "../../format";

export type Selection = number | "calibration";

export function TargetList({
  targets,
  selected,
  onSelect,
  sessions,
  session,
  onSession,
}: {
  targets: Target[];
  selected: Selection | undefined;
  onSelect: (s: Selection) => void;
  sessions: Session[];
  session: number | undefined;
  onSession: (id: number | undefined) => void;
}) {
  return (
    <nav aria-label="Targets">
      <ul className="target-list">
        {targets.map((t) => (
          <li key={t.id}>
            <button
              className={`target ${selected === t.id ? "active" : ""}`}
              aria-current={selected === t.id ? "true" : undefined}
              onClick={() => onSelect(t.id)}
            >
              <span className="name">{t.name}</span>
              <span className="muted small">
                {t.frame_count} frames · {hhmm(t.total_exposure_s)}
                {(t.archived_count ?? 0) > 0 && ` · ${t.archived_count} archived`}
              </span>
            </button>
            {selected === t.id && sessions.length > 0 && (
              <ul className="session-list" aria-label={`Sessions of ${t.name}`}>
                <li>
                  <button className={`session ${session === undefined ? "active" : ""}`} onClick={() => onSession(undefined)}>
                    All sessions
                  </button>
                </li>
                {sessions.map((s) => (
                  <li key={s.id}>
                    <button
                      className={`session ${session === s.id ? "active" : ""}`}
                      onClick={() => onSession(s.id)}
                      title={s.path}
                    >
                      {s.date}
                      {s.site && <span className="muted"> · {s.site}</span>}
                      <span className="muted small">
                        {" "}
                        {s.light_count} · {hhmm(s.total_exposure_s)}
                        {(s.archived_count ?? 0) > 0 && (
                          <span className="pill small-pill" title="raw frames in the archive">
                            {s.archived_count} archived
                          </span>
                        )}
                      </span>
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </li>
        ))}
        <li>
          <button
            className={`target ${selected === "calibration" ? "active" : ""}`}
            aria-current={selected === "calibration" ? "true" : undefined}
            onClick={() => onSelect("calibration")}
          >
            <span className="name">Calibration frames</span>
            <span className="muted small">darks, flats, bias (shared per camera)</span>
          </button>
        </li>
      </ul>
    </nav>
  );
}
