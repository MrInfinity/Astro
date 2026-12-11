// Publishing: acquisition card + web bundle + upload to a gallery destination.
import { useCallback, useEffect, useMemo, useState } from "react";
import {
  errorText,
  libraryApi,
  publishApi,
  type AcquisitionCard,
  type GalleryImage,
  type LibraryStack,
  type PublishDone,
  type PublishProgress,
  type PublishSettings,
  type ServerEvent,
} from "../../api";
import { Empty, Loading, ProgressBar } from "../../components";
import { useServerEvent } from "../../events";
import { basename, dateTime } from "../../format";
import { loadGear } from "../../sites";
import { CardEditor, totalIntegration } from "./CardEditor";
import { clearHandoff, peekHandoff, type PublishHandoff } from "./handoff";

const GEAR_KEY = "publish.gear";
const AUTHOR_KEY = "publish.author";
const DEST_KEY = "publish.destination";
const BUNDLE_ONLY = "__bundle_only__";
const DRAFT_KEY = "publish.draft";

interface Draft {
  image: string;
  stack: string;
  recipe: unknown;
  card: AcquisitionCard;
  slug: string;
}

function loadDraft(): Draft | undefined {
  try {
    const v = sessionStorage.getItem(DRAFT_KEY);
    return v ? (JSON.parse(v) as Draft) : undefined;
  } catch {
    return undefined;
  }
}

const EMPTY_CARD: AcquisitionCard = {
  title: "",
  target: "",
  gear: { other: [] },
  lights: [],
  dates: [],
  processing: [],
};

/** Same rule as the server: lowercase letters, digits and single dashes. */
export function slugify(s: string): string {
  return s
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 80);
}

function validSlug(s: string): boolean {
  return /^[a-z0-9]+(-[a-z0-9]+)*$/.test(s);
}

/** Fill empty gear fields from what was typed last time and from the Plan page's optics. */
function withDefaults(card: AcquisitionCard): AcquisitionCard {
  let remembered: Partial<AcquisitionCard["gear"]> = {};
  try {
    remembered = JSON.parse(localStorage.getItem(GEAR_KEY) ?? "{}") as Partial<AcquisitionCard["gear"]>;
  } catch {
    /* ignore */
  }
  const g = loadGear();
  const scope =
    g.focal_mm > 0 && g.aperture_mm > 0 ? `${g.aperture_mm} mm f/${(g.focal_mm / g.aperture_mm).toFixed(1)} (${g.focal_mm} mm)` : null;
  const gear = { ...card.gear };
  for (const k of ["camera", "telescope", "mount", "filter", "guiding"] as const) {
    if (!gear[k]) gear[k] = remembered[k] ?? (k === "telescope" ? scope : null);
  }
  if (!gear.other?.length) gear.other = remembered.other ?? [];
  return { ...card, gear, author: card.author || localStorage.getItem(AUTHOR_KEY) || null };
}

type Run =
  | { state: "idle" }
  | { state: "running"; progress?: PublishProgress }
  | { state: "done"; done: PublishDone };

export function PublishPage() {
  const [handoff] = useState<PublishHandoff | undefined>(peekHandoff);
  // The work in progress survives switching pages (this tab only).
  const [saved] = useState(() => loadDraft());
  const [image, setImage] = useState(handoff?.image ?? saved?.image ?? localStorage.getItem("publish.image") ?? "");
  const [stack, setStack] = useState(handoff?.stack ?? saved?.stack ?? "");
  const [recipe] = useState<unknown>(handoff ? handoff.recipe : saved?.recipe);
  const [stacks, setStacks] = useState<LibraryStack[]>([]);
  const [card, setCard] = useState<AcquisitionCard>(() => (saved && !handoff ? saved.card : withDefaults(EMPTY_CARD)));
  const [drafting, setDrafting] = useState(false);
  const [slug, setSlug] = useState(saved && !handoff ? saved.slug : "");
  useEffect(() => {
    sessionStorage.setItem(DRAFT_KEY, JSON.stringify({ image, stack, recipe, card, slug } satisfies Draft));
  }, [image, stack, recipe, card, slug]);
  const [settings, setSettings] = useState<PublishSettings>();
  const [settingsError, setSettingsError] = useState<string>();
  const [dest, setDest] = useState(() => localStorage.getItem(DEST_KEY) ?? BUNDLE_ONLY);
  const [annotate, setAnnotate] = useState(true);
  const [run, setRun] = useState<Run>({ state: "idle" });
  const [error, setError] = useState<string>();
  const [bundles, setBundles] = useState<{ path: string; image: GalleryImage }[]>();

  const loadStatus = useCallback(() => {
    publishApi.status().then(
      (s) => {
        setBundles(s.bundles);
        setRun((r) => (s.running && r.state === "idle" ? { state: "running" } : r));
      },
      (e) => setSettingsError(errorText(e)),
    );
  }, []);

  useEffect(() => {
    libraryApi.stacks().then(setStacks, () => undefined);
    publishApi.settings().then(setSettings, (e) => setSettingsError(errorText(e)));
    loadStatus();
  }, [loadStatus]);

  const draft = useCallback(
    async (img: string, st: string, rec: unknown) => {
      setDrafting(true);
      setError(undefined);
      try {
        const c = await publishApi.card({ image: img.trim() || undefined, stack: st || undefined, recipe: rec ?? undefined });
        setCard(withDefaults(c));
      } catch (e) {
        setError(`Drafting the card: ${errorText(e)}`);
      } finally {
        setDrafting(false);
      }
    },
    [],
  );

  // Coming from the Process page: draft the card straight away.
  useEffect(() => {
    if (!handoff) return;
    clearHandoff();
    void draft(handoff.image, handoff.stack ?? "", handoff.recipe);
  }, [handoff, draft]);

  useServerEvent("publish.", (e: ServerEvent) => {
    if (e.type === "publish.progress") setRun({ state: "running", progress: e.data as PublishProgress });
    if (e.type === "publish.done") {
      setRun({ state: "done", done: e.data as PublishDone });
      loadStatus();
    }
  });

  const autoSlug = useMemo(
    () => slugify(`${card.title || card.target} ${card.dates[card.dates.length - 1] ?? ""}`),
    [card.title, card.target, card.dates],
  );
  const slugOk = slug.trim() === "" || validSlug(slug.trim());

  const publish = async () => {
    setError(undefined);
    const c: AcquisitionCard = {
      ...card,
      processing: card.processing.map((s) => s.trim()).filter(Boolean),
      total_integration_s: totalIntegration(card.lights) || null,
    };
    localStorage.setItem(GEAR_KEY, JSON.stringify(card.gear));
    if (card.author) localStorage.setItem(AUTHOR_KEY, card.author);
    localStorage.setItem("publish.image", image.trim());
    localStorage.setItem(DEST_KEY, dest);
    try {
      setRun({ state: "running" });
      await publishApi.start({
        image: image.trim(),
        card: c,
        slug: slug.trim() || undefined,
        metadata: { title: c.title || c.target, artist: c.author ?? null },
        ...(dest === BUNDLE_ONLY ? { bundle_only: true } : { destination_name: dest }),
        annotate,
      });
    } catch (e) {
      setRun({ state: "idle" });
      setError(errorText(e));
    }
  };

  const destinations = settings?.destinations ?? [];
  const base = settings?.options.public_base_url?.replace(/\/+$/, "");
  const running = run.state === "running";

  return (
    <main className="publish">
      <section className="card wide">
        <h2>Image</h2>
        <div className="row">
          <label className="grow">
            Processed image on the astrod machine (TIFF, PNG, XISF or FITS, display-stretched)
            <input value={image} onChange={(e) => setImage(e.target.value)} spellCheck={false} placeholder="D:\astro\M42\stack_processed.tif" />
          </label>
          {stacks.length > 0 && (
            <label>
              From stack (for the card)
              <select value={stack} onChange={(e) => setStack(e.target.value)}>
                <option value="">—</option>
                {stacks.map((s) => (
                  <option key={s.id} value={s.path}>
                    {s.target_slug} · {basename(s.path)}
                  </option>
                ))}
              </select>
            </label>
          )}
          <button onClick={() => void draft(image, stack, recipe)} disabled={drafting || (!image.trim() && !stack)}>
            {drafting ? "Drafting…" : "Fill card from library"}
          </button>
        </div>
        {image.trim() && /\.(tiff?|png)$/i.test(image.trim()) && (
          <p className="small muted">
            TIFF/PNG carry no plate solution, so there is no annotated version. Render as XISF from a solved stack to get one.
          </p>
        )}
        {image.trim() && !/\.(xisf|fits?|fts|tiff?|png)$/i.test(image.trim()) && (
          <p className="small warn-text">Publishing reads TIFF, PNG, XISF and FITS images.</p>
        )}
        {handoff && <p className="small muted">From the Process page: {basename(handoff.image)} with its recipe.</p>}
      </section>

      <section className="card wide">
        <h2>Acquisition card</h2>
        {drafting ? <Loading what="Drafting the card" /> : <CardEditor card={card} onChange={setCard} />}
      </section>

      <section className="card wide">
        <h2>Publish</h2>
        {settingsError && <p className="bad-text small">{settingsError}</p>}
        <div className="row">
          <label>
            Slug (URL name)
            <input
              value={slug}
              onChange={(e) => setSlug(e.target.value)}
              placeholder={autoSlug || "m42-2026-12-10"}
              aria-invalid={!slugOk}
              spellCheck={false}
            />
          </label>
          <label>
            Destination
            <select value={destinations.some((d) => d.name === dest) ? dest : BUNDLE_ONLY} onChange={(e) => setDest(e.target.value)}>
              <option value={BUNDLE_ONLY}>Build the bundle only</option>
              {destinations.map((d) => (
                <option key={d.name} value={d.name}>
                  {d.name} ({d.destination.kind === "sftp" ? `sftp ${d.destination.host}` : d.destination.path})
                </option>
              ))}
            </select>
          </label>
          <label className="check">
            <input type="checkbox" checked={annotate} onChange={(e) => setAnnotate(e.target.checked)} />
            Annotated version (needs a plate-solved image and the object catalog)
          </label>
        </div>
        {!slugOk && <p className="small bad-text">Lowercase letters, digits and single dashes only.</p>}
        {destinations.length === 0 && (
          <p className="small muted">
            No destinations yet — add a gallery folder or SFTP server in <a href="#/settings">Settings → Publishing</a>.
          </p>
        )}
        <div className="row">
          <button className="primary" onClick={() => void publish()} disabled={running || !image.trim() || !slugOk}>
            {running ? "Publishing…" : dest === BUNDLE_ONLY ? "Build bundle" : "Build & publish"}
          </button>
          {running && (
            <button className="ghost" onClick={() => void publishApi.cancel().catch(() => undefined)}>
              Cancel
            </button>
          )}
        </div>
        {error && (
          <p className="bad-text small" role="alert">
            {error}
          </p>
        )}
        {run.state === "running" && (
          <div aria-live="polite">
            {run.progress?.total ? (
              <ProgressBar value={run.progress.done! / run.progress.total} label="Publishing" />
            ) : (
              <ProgressBar value={0.05} label="Publishing" />
            )}
            <p className="small muted">
              {run.progress ? `${run.progress.stage}: ${run.progress.message}` : "Starting…"}
            </p>
          </div>
        )}
        {run.state === "done" && <PublishResult done={run.done} base={base} />}
      </section>

      <section className="card wide">
        <h2>Built bundles</h2>
        {!bundles && !settingsError && <Loading />}
        {bundles?.length === 0 && <Empty title="Nothing published yet" />}
        {bundles && bundles.length > 0 && (
          <div className="table-wrap">
            <table className="data">
              <thead>
                <tr>
                  <th>Title</th>
                  <th>Slug</th>
                  <th>Integration</th>
                  <th>Size</th>
                  <th>Built</th>
                  <th>Folder</th>
                </tr>
              </thead>
              <tbody>
                {bundles.map((b) => (
                  <tr key={b.path}>
                    <td>{b.image.title || b.image.target}</td>
                    <td>
                      {base ? (
                        <a href={`${base}/#${b.image.slug}`} target="_blank" rel="noreferrer">
                          {b.image.slug}
                        </a>
                      ) : (
                        b.image.slug
                      )}
                    </td>
                    <td>{b.image.integration?.total ?? "–"}</td>
                    <td>
                      {b.image.width}×{b.image.height}
                    </td>
                    <td>{b.image.created ? dateTime(b.image.created) : "–"}</td>
                    <td className="file" title={b.path}>
                      {b.path}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </main>
  );
}

function PublishResult({ done, base }: { done: PublishDone; base?: string }) {
  if (!done.ok)
    return (
      <p className="bad-text" role="alert">
        Publishing failed: {done.error}
      </p>
    );
  const r = done.result;
  // The report links the gallery viewer (`#slug`) and, separately, the bundle folder.
  const url = r.report?.url ?? (base ? `${base}/#${r.slug}` : null);
  const folder = r.report?.bundle_url ?? null;
  return (
    <div className="publish-result">
      <p className="ok-text big-text">✓ {r.uploaded ? "Published" : "Bundle built"}: {r.slug}</p>
      {url && (
        <p>
          <a href={url} target="_blank" rel="noreferrer">
            {url}
          </a>
        </p>
      )}
      {folder && (
        <p className="small">
          Bundle folder: <a href={folder} target="_blank" rel="noreferrer">{folder}</a>
        </p>
      )}
      <p className="small muted path">Bundle: {r.bundle}</p>
      {r.report && (
        <p className="small">
          {r.report.files} files uploaded · gallery now has {r.report.gallery_entries} image
          {r.report.gallery_entries === 1 ? "" : "s"}
          {r.report.wrote_index_html ? " · wrote index.html" : ""}
        </p>
      )}
      {r.report?.webhook_error && <p className="small warn-text">Webhook failed: {r.report.webhook_error}</p>}
    </div>
  );
}
