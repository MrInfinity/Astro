import { useEffect, useState } from "react";
import { errorText, skyApi, type FieldOfView } from "../../api";
import { Facts } from "../../components";
import { num } from "../../format";
import { DEFAULT_GEAR, type Gear } from "../../sites";

function arcmin(deg: number): string {
  return deg >= 2 ? `${num(deg, 2)}°` : `${num(deg * 60, 1)}′`;
}

/** Sensor + optics → field of view and pixel scale (from `/sky/fov`). */
export function GearPanel({
  gear,
  onChange,
  objectSize,
  objectLabel,
}: {
  gear: Gear;
  onChange: (g: Gear) => void;
  objectSize?: [number, number];
  objectLabel?: string;
}) {
  const [fov, setFov] = useState<FieldOfView>();
  const [error, setError] = useState<string>();

  useEffect(() => {
    const ok = [gear.width_px, gear.height_px, gear.pixel_um, gear.focal_mm].every((v) => Number.isFinite(v) && v > 0);
    if (!ok) {
      setFov(undefined);
      setError("All values must be positive.");
      return;
    }
    let alive = true;
    const t = window.setTimeout(() => {
      skyApi.fov(Math.round(gear.width_px), Math.round(gear.height_px), gear.pixel_um, gear.focal_mm).then(
        (f) => {
          if (!alive) return;
          setFov(f);
          setError(undefined);
        },
        (e) => alive && setError(errorText(e)),
      );
    }, 200);
    return () => {
      alive = false;
      window.clearTimeout(t);
    };
  }, [gear.width_px, gear.height_px, gear.pixel_um, gear.focal_mm]);

  const field = (k: keyof Gear, label: string, step: number) => (
    <label>
      {label}
      <input
        type="number"
        inputMode="decimal"
        step={step}
        min={0}
        value={Number.isFinite(gear[k]) ? gear[k] : ""}
        onChange={(e) => onChange({ ...gear, [k]: e.target.valueAsNumber })}
      />
    </label>
  );
  const ratio = gear.aperture_mm > 0 ? gear.focal_mm / gear.aperture_mm : NaN;
  const fill = fov && objectSize ? (objectSize[0] / 60 / fov.width_deg) * 100 : undefined;

  return (
    <div>
      <div className="row">
        {field("width_px", "Sensor width (px)", 1)}
        {field("height_px", "Sensor height (px)", 1)}
        {field("pixel_um", "Pixel size (µm)", 0.01)}
        {field("focal_mm", "Focal length (mm)", 1)}
        {field("aperture_mm", "Aperture (mm)", 1)}
      </div>
      {error && <p className="small bad-text">{error}</p>}
      {fov && (
        <Facts
          items={[
            ["Pixel scale", `${num(fov.pixel_scale_arcsec, 2)}″/px`],
            ["Field", `${arcmin(fov.width_deg)} × ${arcmin(fov.height_deg)}`],
            ["Diagonal", arcmin(fov.diagonal_deg)],
            ["Focal ratio", Number.isFinite(ratio) ? `f/${num(ratio, 1)}` : "–"],
          ]}
        />
      )}
      {fill !== undefined && objectSize && (
        <p className="small">
          {objectLabel ?? "Target"} is {num(objectSize[0], 0)}′ × {num(objectSize[1], 0)}′ — about {num(fill, 0)}% of
          the frame width{fill > 90 ? ", consider a mosaic or shorter focal length" : fill < 10 ? ", small in this field" : ""}.
        </p>
      )}
      <button className="ghost small-btn" onClick={() => onChange(DEFAULT_GEAR)}>
        Reset to Nikon D5600 + RedCat 51
      </button>
    </div>
  );
}
