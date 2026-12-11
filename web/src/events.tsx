import { createContext, useContext, useEffect, useRef, type ReactNode } from "react";
import type { ServerEvent } from "./api";
import { type LinkState, useEvents } from "./useEvents";

type Listener = (e: ServerEvent) => void;

interface Bus {
  link: LinkState;
  subscribe: (l: Listener) => () => void;
}

const EventsContext = createContext<Bus | null>(null);

/** One WebSocket to astrod shared by every page; pages subscribe with {@link useServerEvent}. */
export function EventsProvider({ children }: { children: ReactNode }) {
  const listeners = useRef(new Set<Listener>());
  const link = useEvents((e) => listeners.current.forEach((l) => l(e)));
  const subscribe = (l: Listener) => {
    listeners.current.add(l);
    return () => void listeners.current.delete(l);
  };
  return <EventsContext.Provider value={{ link, subscribe }}>{children}</EventsContext.Provider>;
}

export function useLink(): LinkState {
  return useContext(EventsContext)?.link ?? "closed";
}

/** Call `handler` for every event whose type starts with `prefix` (empty prefix = all events). */
export function useServerEvent(prefix: string, handler: Listener) {
  const bus = useContext(EventsContext);
  const h = useRef(handler);
  h.current = handler;
  useEffect(() => {
    if (!bus) return;
    return bus.subscribe((e) => {
      if (e.type.startsWith(prefix)) h.current(e);
    });
  }, [bus, prefix]);
}
