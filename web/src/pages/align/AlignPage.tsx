// Align: plate-solve framing assistant and three-point polar alignment (DESIGN §4.4–4.5).
import { useEffect, useState } from "react";
import { FramingPanel } from "./FramingPanel";
import { PolarWizard } from "./PolarWizard";
import { DEV, useCamera } from "./shared";
import { CameraBar, SetupHint } from "./widgets";

type Tool = "framing" | "polar";

function toolFromHash(): Tool {
  return location.hash.includes("/polar") ? "polar" : "framing";
}

export function AlignPage() {
  const cam = useCamera();
  const [tool, setTool] = useState<Tool>(toolFromHash);
  const [simulate, setSimulate] = useState(() => DEV && sessionStorage.getItem("align.sim") === "1");

  useEffect(() => {
    const on = () => setTool(toolFromHash());
    window.addEventListener("hashchange", on);
    return () => window.removeEventListener("hashchange", on);
  }, []);
  useEffect(() => sessionStorage.setItem("align.sim", simulate ? "1" : "0"), [simulate]);

  const noSolver = cam.solver && !cam.solver.available && !simulate;

  return (
    <main className="single align-page">
      <nav className="segmented" aria-label="Alignment tool">
        <a href="#/align/framing" className={tool === "framing" ? "active" : undefined}>
          Framing
        </a>
        <a href="#/align/polar" className={tool === "polar" ? "active" : undefined}>
          Polar alignment
        </a>
      </nav>

      <section className="card wide">
        <h2>Camera</h2>
        <CameraBar cam={cam} simulate={simulate} />
        {DEV && (
          <label className="check big-check dev-toggle">
            <input type="checkbox" checked={simulate} onChange={(e) => setSimulate(e.target.checked)} />
            Use simulated solutions (dev)
          </label>
        )}
        {noSolver && (
          <details className="align-failure setup">
            <summary>
              <strong>No plate solver configured</strong> — take &amp; solve will fail until one is installed.
            </summary>
            <SetupHint />
          </details>
        )}
      </section>

      {tool === "framing" ? <FramingPanel cam={cam} simulate={simulate} /> : <PolarWizard cam={cam} simulate={simulate} />}
    </main>
  );
}
