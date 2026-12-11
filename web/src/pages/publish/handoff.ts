// Hand a rendered image from the Process page to the Publish page.

export interface PublishHandoff {
  image: string;
  /** The stack the image was processed from (for the card's acquisition data). */
  stack?: string;
  recipe?: unknown;
}

const KEY = "publish.handoff";

export function openPublish(h: PublishHandoff) {
  sessionStorage.setItem(KEY, JSON.stringify(h));
  location.hash = "#/publish";
}

/** The pending handoff (call {@link clearHandoff} once it has been used). */
export function peekHandoff(): PublishHandoff | undefined {
  try {
    const v = sessionStorage.getItem(KEY);
    return v ? (JSON.parse(v) as PublishHandoff) : undefined;
  } catch {
    return undefined;
  }
}

export function clearHandoff() {
  sessionStorage.removeItem(KEY);
}
