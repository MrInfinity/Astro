import type { Device, FrameSummary } from "../../api";
import { useWakeLock, unlockAudio } from "./notify";
import { RunPanel } from "./RunPanel";
import { SequenceEditor } from "./SequenceEditor";
import { isActive, sequenceApi, type Sequence } from "./types";
import { useSequence } from "./useSequence";
import { BahtinovPanel } from "./BahtinovPanel";
import type { SavedSite } from "../../sites";

/** Sequencer cards of the Capture page: run monitor, sequence editor and Bahtinov focus aid. */
export function CaptureSequence({ devices, lastFrame }: { devices: Device[]; lastFrame?: FrameSummary }) {
  const { view, refresh } = useSequence();
  const running = isActive(view.state);
  const wake = useWakeLock(running);

  const mount = devices.find((d) => d.kind === "mount" && (d.state.state === "connected" || d.state.state === "busy"));
  const mountRaOnly = mount ? mount.capabilities.includes("ra-only") : undefined;

  const start = async (sequence: Sequence, site?: SavedSite) => {
    unlockAudio();
    await sequenceApi.start({ sequence, site: site ? { lat_deg: site.lat_deg, lon_deg: site.lon_deg } : undefined });
    await refresh();
  };

  // The newest light frame from the sequencer, else the last manual exposure.
  const lastSeq = [...view.frames].reverse().find((f) => f.kind === "light");
  const lastPath = lastSeq?.path ?? lastFrame?.path ?? undefined;
  const imageSize: [number, number] | undefined =
    lastSeq?.width && lastSeq.height
      ? [lastSeq.width, lastSeq.height]
      : lastFrame
        ? [lastFrame.width, lastFrame.height]
        : undefined;

  return (
    <>
      <section className="card wide run-card">
        <h2>Sequence</h2>
        {view.error && <p className="small bad-text">Sequencer: {view.error}</p>}
        <RunPanel view={view} wake={wake} onChanged={() => void refresh()} />
      </section>
      <section className="card wide">
        <details open={!running}>
          <summary>
            <h2 className="inline-h">Sequence editor</h2>
          </summary>
          <SequenceEditor onStart={start} canStart={!running && view.state.state !== "stopping"} mountRaOnly={mountRaOnly} />
        </details>
      </section>
      <section className="card">
        <details>
          <summary>
            <h2 className="inline-h">Bahtinov focus</h2>
          </summary>
          <BahtinovPanel lastPath={lastPath} imageSize={imageSize} />
        </details>
      </section>
    </>
  );
}
