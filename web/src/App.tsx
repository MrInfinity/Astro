import { useEffect, useRef, useState, type ReactNode } from "react";
import { api, onPairingRequired, pairApi, type SystemInfo } from "./api";
import { EventsProvider, useLink, useServerEvent } from "./events";
import { AlignPage } from "./pages/align/AlignPage";
import { CapturePage } from "./pages/Capture";
import { isActive, sequenceApi } from "./pages/capture/types";
import { JobsPage } from "./pages/Jobs";
import { LibraryPage } from "./pages/library/LibraryPage";
import { MonitorPage } from "./pages/monitor/MonitorPage";
import { PairPage, Unpaired } from "./pages/pair/PairPage";
import { PlanPage } from "./pages/plan/PlanPage";
import { ProcessPage } from "./pages/process/ProcessPage";
import { NightscapePage } from "./pages/nightscape/NightscapePage";
import { PlanetaryPage } from "./pages/planetary/PlanetaryPage";
import { PublishPage } from "./pages/publish/PublishPage";
import { SettingsPage } from "./pages/settings/SettingsPage";
import { StackPage } from "./pages/stack/StackPage";

type PageId =
  | "monitor"
  | "plan"
  | "align"
  | "capture"
  | "library"
  | "stack"
  | "process"
  | "jobs"
  | "planetary"
  | "nightscape"
  | "publish"
  | "settings"
  | "pair";

/** Tabs; `phone` ones stay in the bar on narrow screens, the rest go into "More". */
const PAGES: { id: PageId; label: string; phone: boolean }[] = [
  { id: "monitor", label: "Monitor", phone: true },
  { id: "plan", label: "Plan", phone: true },
  { id: "align", label: "Align", phone: true },
  { id: "capture", label: "Capture", phone: true },
  { id: "library", label: "Library", phone: false },
  { id: "stack", label: "Stack", phone: false },
  { id: "process", label: "Process", phone: false },
  { id: "planetary", label: "Planetary", phone: false },
  { id: "nightscape", label: "Nightscape", phone: false },
  { id: "publish", label: "Publish", phone: false },
  { id: "jobs", label: "Jobs", phone: false },
];
const HIDDEN: PageId[] = ["settings", "pair"];

const NARROW = "(max-width: 640px)";

function hashParts(): string[] {
  return location.hash.replace(/^#\/?/, "").split("/");
}

function currentPage(): PageId {
  const id = hashParts()[0] as PageId;
  return PAGES.some((p) => p.id === id) || HIDDEN.includes(id) ? id : "capture";
}

function useNarrow(): boolean {
  const [narrow, setNarrow] = useState(() => matchMedia(NARROW).matches);
  useEffect(() => {
    const m = matchMedia(NARROW);
    const on = () => setNarrow(m.matches);
    m.addEventListener("change", on);
    return () => m.removeEventListener("change", on);
  }, []);
  return narrow;
}

export function App() {
  return (
    <EventsProvider>
      <Shell />
    </EventsProvider>
  );
}

function Shell() {
  const link = useLink();
  const [page, setPage] = useState<PageId>(currentPage);
  const [system, setSystem] = useState<SystemInfo>();
  const [error, setError] = useState<string>();
  const [night, setNight] = useState(() => localStorage.getItem("night") === "1");
  const [unpaired, setUnpaired] = useState(false);
  const narrow = useNarrow();

  useEffect(() => onPairingRequired(() => setUnpaired(true)), []);
  // Revoked on the laptop while this page is open: the socket stays up, so ask.
  useServerEvent("pair.revoked", () => {
    pairApi.status().then((s) => !s.authorized && setUnpaired(true), () => undefined);
  });

  useEffect(() => {
    const onHash = () => setPage(currentPage());
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  // Phones opening the bare URL during a run land on the dashboard.
  useEffect(() => {
    if (location.hash || !matchMedia(NARROW).matches) return;
    sequenceApi.status().then(
      (s) => {
        if (!location.hash && isActive(s.state)) location.hash = "#/monitor";
      },
      () => undefined,
    );
  }, []);

  useEffect(() => {
    api.system().then(
      (s) => {
        setSystem(s);
        setUnpaired(false);
        // The connection is back: drop a stale "cannot reach astrod" banner.
        setError(undefined);
      },
      (e) => setError(String(e)),
    );
  }, [link]);

  useEffect(() => {
    document.documentElement.classList.toggle("night", night);
    localStorage.setItem("night", night ? "1" : "0");
  }, [night]);

  let content: ReactNode;
  switch (page) {
    case "monitor":
      content = <MonitorPage />;
      break;
    case "capture":
      content = <CapturePage onError={setError} />;
      break;
    case "align":
      content = <AlignPage />;
      break;
    case "plan":
      content = <PlanPage />;
      break;
    case "library":
      content = <LibraryPage onError={setError} />;
      break;
    case "stack":
      content = <StackPage onError={setError} />;
      break;
    case "process":
      content = <ProcessPage onError={setError} />;
      break;
    case "jobs":
      content = <JobsPage onError={setError} />;
      break;
    case "planetary":
      content = <PlanetaryPage />;
      break;
    case "nightscape":
      content = <NightscapePage />;
      break;
    case "publish":
      content = <PublishPage />;
      break;
    case "settings":
      content = <SettingsPage />;
      break;
    case "pair":
      content = <PairPage code={(hashParts()[1] ?? "").split("?")[0]} desktop={/[?&]desktop=1/.test(location.hash)} />;
      break;
  }

  // An unpaired phone sees only the pairing screen (the pair page itself stays reachable).
  if (unpaired) {
    return <div className="app">{page === "pair" ? content : <Unpaired />}</div>;
  }

  const tabs = narrow ? PAGES.filter((p) => p.phone) : PAGES;
  const more = narrow ? PAGES.filter((p) => !p.phone) : [];
  const moreActive = more.find((p) => p.id === page);

  return (
    <div className="app">
      <header>
        <h1>astro-app</h1>
        <nav className="tabs" aria-label="Sections">
          {tabs.map((p) => (
            <a key={p.id} href={`#/${p.id}`} className={p.id === page ? "active" : undefined}>
              {p.label}
            </a>
          ))}
          {more.length > 0 && <MoreMenu items={more} active={moreActive?.label} />}
        </nav>
        <span className="spacer" />
        <span className={`pill ${link === "open" ? "ok" : "bad"}`}>{link === "open" ? "live" : link}</span>
        {system?.simulation && <span className="pill sim">simulation</span>}
        <a
          href="#/settings"
          className={`icon-link ${page === "settings" ? "active" : ""}`}
          title="Settings, pairing, notifications"
          aria-label="Settings"
        >
          ⚙
        </a>
        <button className="ghost" onClick={() => setNight((n) => !n)} title="Red night-vision mode">
          {night ? "Day" : "Night"}
        </button>
      </header>

      {error && (
        <div className="error" role="alert" onClick={() => setError(undefined)}>
          {error}
        </div>
      )}

      {content}

      <footer className="muted small">
        {system && `astrod ${system.version} · ${system.os}/${system.arch} · ${system.libraw} · captures: ${system.capture_dir}`}
      </footer>
    </div>
  );
}

/** Overflow tabs on phones. */
function MoreMenu({ items, active }: { items: { id: PageId; label: string }[]; active?: string }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const close = () => setOpen(false);
    const outside = (e: PointerEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    window.addEventListener("hashchange", close);
    document.addEventListener("pointerdown", outside);
    return () => {
      window.removeEventListener("hashchange", close);
      document.removeEventListener("pointerdown", outside);
    };
  }, []);
  return (
    <div className="more" ref={ref}>
      <button
        className={`more-btn ${active ? "active" : ""}`}
        aria-expanded={open}
        aria-haspopup="menu"
        onClick={() => setOpen((o) => !o)}
      >
        {active ?? "More"} ▾
      </button>
      {open && (
        <div className="more-menu" role="menu">
          {items.map((p) => (
            <a key={p.id} role="menuitem" href={`#/${p.id}`}>
              {p.label}
            </a>
          ))}
          <a role="menuitem" href="#/settings">
            Settings
          </a>
        </div>
      )}
    </div>
  );
}
