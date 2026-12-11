import { useEffect, useRef, useState } from "react";
import { eventsUrl, type ServerEvent } from "./api";

export type LinkState = "connecting" | "open" | "closed";

/** Subscribe to astrod's event stream, reconnecting with backoff when the link drops. */
export function useEvents(onEvent: (e: ServerEvent) => void): LinkState {
  const [state, setState] = useState<LinkState>("connecting");
  const handler = useRef(onEvent);
  handler.current = onEvent;

  useEffect(() => {
    let socket: WebSocket | undefined;
    let retry = 500;
    let timer: number | undefined;
    let stopped = false;

    const open = () => {
      setState("connecting");
      socket = new WebSocket(eventsUrl());
      socket.onopen = () => {
        retry = 500;
        setState("open");
      };
      socket.onmessage = (m) => {
        try {
          handler.current(JSON.parse(m.data as string) as ServerEvent);
        } catch {
          /* ignore malformed messages */
        }
      };
      socket.onclose = () => {
        setState("closed");
        if (!stopped) {
          timer = window.setTimeout(open, retry);
          retry = Math.min(retry * 2, 10_000);
        }
      };
    };
    open();
    return () => {
      stopped = true;
      window.clearTimeout(timer);
      socket?.close();
    };
  }, []);

  return state;
}
