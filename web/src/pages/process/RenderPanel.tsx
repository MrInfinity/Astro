import { useEffect, useState } from "react";
import { errorText } from "../../api";
import { JobCard } from "../JobCard";
import { useJob } from "../useJobs";
import { processApi, type Recipe } from "./types";
import { openPublish } from "../publish/handoff";

const FORMATS = [
  { ext: "xisf", label: "XISF (32-bit float, for further processing)" },
  { ext: "tif", label: "TIFF 16-bit" },
  { ext: "png", label: "PNG 16-bit" },
  { ext: "jpg", label: "JPEG (sharing)" },
];

/** `<dir>/<name>_processed.<ext>` next to the input. */
function defaultOutput(input: string, ext: string): string {
  const m = /^(.*[\\/])?([^\\/]*?)(\.[^.\\/]*)?$/.exec(input);
  const dir = m?.[1] ?? "";
  const name = m?.[2] || "processed";
  return `${dir}${name}_processed.${ext}`;
}

/** Full-resolution render as a background job. */
export function RenderPanel({ recipe, input, disabled }: { recipe: Recipe; input: string; disabled: boolean }) {
  const [rendered, setRendered] = useState<string>();
  const [ext, setExt] = useState("tif");
  const [output, setOutput] = useState(() => defaultOutput(input, "tif"));
  const [edited, setEdited] = useState(false);
  const [jobId, setJobId] = useState<number>();
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const job = useJob(jobId);

  useEffect(() => {
    if (!edited) setOutput(defaultOutput(input, ext));
  }, [input, ext, edited]);

  const changeExt = (e: string) => {
    setExt(e);
    if (edited) setOutput((o) => o.replace(/\.[^.\\/]*$/, "") + `.${e}`);
  };

  const render = async () => {
    setBusy(true);
    setError(undefined);
    try {
      const j = await processApi.render(recipe, recipe.inputs, output.trim());
      setJobId(j.id);
      setRendered(output.trim());
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="render">
      <div className="row">
        <label>
          Format
          <select value={ext} onChange={(e) => changeExt(e.target.value)}>
            {FORMATS.map((f) => (
              <option key={f.ext} value={f.ext}>
                {f.label}
              </option>
            ))}
          </select>
        </label>
        <label className="grow">
          Output file
          <input
            value={output}
            onChange={(e) => {
              setOutput(e.target.value);
              setEdited(true);
            }}
            spellCheck={false}
          />
        </label>
        <button className="primary" onClick={render} disabled={disabled || busy || !output.trim()}>
          {busy ? "Submitting…" : "Render full resolution"}
        </button>
      </div>
      {edited && (
        <button className="ghost small-btn" onClick={() => setEdited(false)}>
          Reset to the default path
        </button>
      )}
      {error && (
        <p className="small bad-text" role="alert">
          {error}
        </p>
      )}
      {job && <JobCard job={job} expanded={job.state === "done" || job.state === "failed"} onError={setError} />}
      {job?.state === "done" && rendered && (
        <div className="row">
          <button className="primary" onClick={() => openPublish({ image: rendered, stack: input, recipe })}>
            Publish this image…
          </button>
          <span className="small muted">Builds a web gallery bundle with an acquisition card.</span>
        </div>
      )}
    </div>
  );
}
