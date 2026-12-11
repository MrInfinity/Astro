//! Time, coordinates, ephemerides, twilight, target visibility and exposure planning for
//! astro-app (DESIGN §9 session planning, §4.4 plate-solve hints, §4.5 polar alignment).
//!
//! Everything is offline and deterministic; algorithms follow J. Meeus, *Astronomical
//! Algorithms*, 2nd ed. (Willmann-Bell, 1998), and are tested against the book's worked
//! examples. Precision (≈ 1″ for stars, ≈ 10″ for the Moon, seconds of time for rise/set)
//! is far beyond what planning needs.
//!
//! | Module | Contents |
//! |---|---|
//! | [`time`] | Julian dates, TT − UTC (leap seconds, Espenak–Meeus ΔT), GMST/GAST/LST |
//! | [`coords`] | Frames, precession, nutation, aberration, refraction, separation, angles, topocentric |
//! | [`sun`], [`moon`] | Solar and lunar positions, lunar phase |
//! | [`riseset`] | Rise/transit/set (Meeus ch. 15 and crossing search), twilight |
//! | [`site`] | Observing site and horizon profile |
//! | [`visibility`] | Per-night target curves, transit, darkness, Moon, imaging windows |
//! | [`catalog`] | OpenNGC CSV reader, name and cone search |
//! | [`planner`] | Pixel scale, field of view, sky-limited sub length |
//! | [`polar`] | Polar-misalignment drift and field rotation for RA-only trackers |
//!
//! Conventions: angles in degrees; longitudes east-positive; azimuth from North through East;
//! hour angle positive west; Julian dates on the UTC scale unless named `jd_tt`/`jde`.

pub mod catalog;
pub mod coords;
mod math;
pub mod moon;
pub mod planner;
pub mod polar;
pub mod riseset;
pub mod site;
pub mod sun;
pub mod time;
pub mod visibility;

pub use catalog::{Catalog, CatalogObject};
pub use coords::{Equatorial, Horizontal};
pub use riseset::{Body, NightTwilight, RiseTransitSet, SunBelow, night_twilight, rise_transit_set};
pub use site::{HorizonProfile, Site};
pub use visibility::{NightVisibility, VisibilityOptions, night_visibility};
