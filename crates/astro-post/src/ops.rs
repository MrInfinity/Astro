//! Versioned operation registry: `name@version` → pure function of (inputs, JSON params).
//!
//! Every op parses its parameters into a `serde` struct with defaults (`{}`/`null` = all
//! defaults; unknown fields are rejected so typos in recipes fail loudly). When a mask is
//! given, ops that produce images blend `input·(1 − m) + output·m`; mask-producing ops ignore
//! it. New behaviour must get a new version so stored recipes replay identically.

use astro_core::Image;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::background::{BackgroundParams, Surface, extract_background};
use crate::color::{
    NeutralizeParams, SaturationParams, ScnrParams, StarWhiteBalanceParams, neutralize_background, saturation, scnr,
    white_balance_stars,
};
use crate::deconv::{DeconvParams, richardson_lucy};
use crate::masks::{CombineMode, LuminanceMaskParams, StarMaskParams, luminance_mask, star_mask};
use crate::starless::{RecombineParams, ReduceParams, StarRemoveParams, recombine, reduce_stars, remove_stars};
use crate::starlet::{StarletDenoiseParams, denoise};
use crate::stretch::{
    ArcsinhParams, AutoStfParams, CurvesParams, GhsParams, LevelsParams, MtfParams, arcsinh_stretch, auto_stf_stretch,
    curves, ghs_stretch, levels, mtf_stretch,
};
use crate::util::blend_with_mask;
use crate::{PostError, Result, invalid};

/// Result of an op: the main image plus auxiliary products (e.g. the background model).
#[derive(Clone, Debug)]
pub struct OpOutput {
    pub image: Image,
    pub aux: Vec<(String, Image)>,
}

impl OpOutput {
    fn image(image: Image) -> Self {
        Self { image, aux: Vec::new() }
    }
}

/// Description of a registered op.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpInfo {
    pub name: String,
    pub description: String,
    /// The default parameters: a complete, valid example of the parameter object.
    pub params_schema_example: Value,
}

/// Parameters of ops without parameters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NoParams {}

/// Parameters of `mask.blur@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlurParams {
    /// Gaussian σ (px).
    pub sigma: f64,
}

impl Default for BlurParams {
    fn default() -> Self {
        Self { sigma: 2.0 }
    }
}

/// Parameters of `mask.combine@1`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CombineParams {
    pub mode: CombineMode,
}

type RunFn = fn(&Value, &[&Image]) -> Result<OpOutput>;

struct OpDef {
    name: &'static str,
    description: &'static str,
    /// Number of image inputs.
    inputs: usize,
    /// Output is a mask (a node mask is not applied).
    produces_mask: bool,
    example: fn() -> Value,
    canon: fn(&str, &Value) -> Result<Value>,
    run: RunFn,
}

fn parse<P: DeserializeOwned>(op: &str, v: &Value) -> Result<P> {
    let v = if v.is_null() { Value::Object(Default::default()) } else { v.clone() };
    serde_json::from_value(v).map_err(|e| invalid(op, e.to_string()))
}

fn canon<P: DeserializeOwned + Serialize>(op: &str, v: &Value) -> Result<Value> {
    let p: P = parse(op, v)?;
    serde_json::to_value(&p).map_err(|e| invalid(op, e.to_string()))
}

fn example<P: Default + Serialize>() -> Value {
    serde_json::to_value(P::default()).expect("parameter structs serialize")
}

macro_rules! op {
    ($name:literal, $desc:literal, $params:ty, $inputs:expr, $mask:expr, $run:expr) => {
        OpDef {
            name: $name,
            description: $desc,
            inputs: $inputs,
            produces_mask: $mask,
            example: example::<$params>,
            canon: canon::<$params>,
            run: $run,
        }
    };
}

static OPS: &[OpDef] = &[
    op!(
        "background.poly@1",
        "Gradient removal: robust sample grid + 2-D polynomial (degree 1-4); aux `model`",
        BackgroundParams,
        1,
        false,
        |v, i| {
            let o = extract_background(i[0], &parse("background.poly@1", v)?, Surface::Polynomial)?;
            Ok(OpOutput { image: o.image, aux: vec![("model".into(), o.model)] })
        }
    ),
    op!(
        "background.rbf@1",
        "Gradient removal: robust sample grid + smoothing thin-plate spline; aux `model`",
        BackgroundParams,
        1,
        false,
        |v, i| {
            let o = extract_background(i[0], &parse("background.rbf@1", v)?, Surface::ThinPlate)?;
            Ok(OpOutput { image: o.image, aux: vec![("model".into(), o.model)] })
        }
    ),
    op!("stretch.mtf@1", "Midtones transfer function with shadows/highlights clipping", MtfParams, 1, false, |v, i| {
        Ok(OpOutput::image(mtf_stretch(i[0], &parse("stretch.mtf@1", v)?)?))
    }),
    op!(
        "stretch.autostf@1",
        "Automatic screen-transfer stretch (median → target background)",
        AutoStfParams,
        1,
        false,
        |v, i| Ok(OpOutput::image(auto_stf_stretch(i[0], &parse("stretch.autostf@1", v)?)?))
    ),
    op!(
        "stretch.arcsinh@1",
        "Colour-preserving arcsinh stretch (Lupton et al. 2004)",
        ArcsinhParams,
        1,
        false,
        |v, i| { Ok(OpOutput::image(arcsinh_stretch(i[0], &parse("stretch.arcsinh@1", v)?)?)) }
    ),
    op!(
        "stretch.ghs@1",
        "Generalized Hyperbolic Stretch (D = ln(D+1), b, SP, LP, HP)",
        GhsParams,
        1,
        false,
        |v, i| Ok(OpOutput::image(ghs_stretch(i[0], &parse("stretch.ghs@1", v)?)?))
    ),
    op!("curves@1", "Monotone cubic (Fritsch-Carlson) curves", CurvesParams, 1, false, |v, i| {
        Ok(OpOutput::image(curves(i[0], &parse("curves@1", v)?)?))
    }),
    op!("levels@1", "Black/white point, gamma and output range", LevelsParams, 1, false, |v, i| {
        Ok(OpOutput::image(levels(i[0], &parse("levels@1", v)?)?))
    }),
    op!(
        "denoise.starlet@1",
        "Starlet (à trous B3) multiscale k-sigma noise reduction",
        StarletDenoiseParams,
        1,
        false,
        |v, i| Ok(OpOutput::image(denoise(i[0], &parse("denoise.starlet@1", v)?, None)?))
    ),
    op!(
        "deconvolve.rl@1",
        "Richardson-Lucy deconvolution (Gaussian/Moffat PSF, TV regularization, deringing)",
        DeconvParams,
        1,
        false,
        |v, i| Ok(OpOutput::image(richardson_lucy(i[0], &parse("deconvolve.rl@1", v)?)?.image))
    ),
    op!("mask.luminance@1", "Luminance range mask", LuminanceMaskParams, 1, true, |v, i| {
        Ok(OpOutput::image(luminance_mask(i[0], &parse("mask.luminance@1", v)?)?))
    }),
    op!(
        "mask.stars@1",
        "Star mask from detected stars or small-scale starlet structure",
        StarMaskParams,
        1,
        true,
        |v, i| { Ok(OpOutput::image(star_mask(i[0], &parse("mask.stars@1", v)?)?)) }
    ),
    op!("mask.invert@1", "Invert a mask (1 − m)", NoParams, 1, true, |v, i| {
        parse::<NoParams>("mask.invert@1", v)?;
        Ok(OpOutput::image(crate::masks::invert(i[0])))
    }),
    op!("mask.blur@1", "Gaussian blur of a mask", BlurParams, 1, true, |v, i| {
        let p: BlurParams = parse("mask.blur@1", v)?;
        if !(p.sigma >= 0.0 && p.sigma <= 500.0) {
            return Err(invalid("mask.blur@1", "sigma must be in [0, 500]"));
        }
        Ok(OpOutput::image(crate::masks::blur(i[0], p.sigma)))
    }),
    op!("mask.combine@1", "Combine two masks (min/max/multiply/add/subtract)", CombineParams, 2, true, |v, i| {
        let p: CombineParams = parse("mask.combine@1", v)?;
        Ok(OpOutput::image(crate::masks::combine(i[0], i[1], p.mode)?))
    }),
    op!(
        "color.neutralize@1",
        "Background neutralization (equal background medians)",
        NeutralizeParams,
        1,
        false,
        |v, i| { Ok(OpOutput::image(neutralize_background(i[0], &parse("color.neutralize@1", v)?)?)) }
    ),
    op!(
        "color.white_balance_stars@1",
        "White balance so the median detected star is white",
        StarWhiteBalanceParams,
        1,
        false,
        |v, i| Ok(OpOutput::image(white_balance_stars(i[0], &parse("color.white_balance_stars@1", v)?)?.0))
    ),
    op!(
        "color.saturation@1",
        "Lightness-preserving saturation (CIE L*a*b* chroma)",
        SaturationParams,
        1,
        false,
        |v, i| { Ok(OpOutput::image(saturation(i[0], &parse("color.saturation@1", v)?)?)) }
    ),
    op!("color.scnr@1", "SCNR green removal (average/maximum neutral)", ScnrParams, 1, false, |v, i| {
        Ok(OpOutput::image(scnr(i[0], &parse("color.scnr@1", v)?)?))
    }),
    op!(
        "stars.remove@1",
        "Star removal (classical inpainting, or a StarNet-compatible ONNX model); output starless, aux `stars`",
        StarRemoveParams,
        1,
        false,
        |v, i| {
            let p: StarRemoveParams = parse("stars.remove@1", v)?;
            let r = remove_stars(i[0], &p, &|_| {}, &std::sync::atomic::AtomicBool::new(false))?;
            Ok(OpOutput { image: r.starless, aux: vec![("stars".into(), r.stars)] })
        }
    ),
    op!(
        "stars.recombine@1",
        "Recombine starless + stars layers (add or screen) with star intensity and size",
        RecombineParams,
        2,
        false,
        |v, i| Ok(OpOutput::image(recombine(i[0], i[1], &parse("stars.recombine@1", v)?)?))
    ),
    op!(
        "stars.reduce@1",
        "Shrink the stars of a star layer (keeps faint stars; size = FWHM fraction)",
        ReduceParams,
        1,
        false,
        |v, i| Ok(OpOutput::image(reduce_stars(i[0], &parse("stars.reduce@1", v)?)?))
    ),
];

fn find(op: &str) -> Result<&'static OpDef> {
    OPS.iter().find(|d| d.name == op).ok_or_else(|| PostError::UnknownOp(op.to_string()))
}

/// All registered ops with descriptions and default parameters.
pub fn list_ops() -> Vec<OpInfo> {
    OPS.iter()
        .map(|d| OpInfo {
            name: d.name.to_string(),
            description: d.description.to_string(),
            params_schema_example: (d.example)(),
        })
        .collect()
}

/// Number of image inputs an op takes.
pub fn op_input_count(op: &str) -> Result<usize> {
    Ok(find(op)?.inputs)
}

/// Parameters after parsing and re-serialization (defaults filled in): equal for every
/// spelling of the same parameters, so suitable for cache keys.
pub fn canonical_params(op: &str, params: &Value) -> Result<Value> {
    let d = find(op)?;
    (d.canon)(d.name, params)
}

/// Apply a single-input op.
pub fn apply_op(op: &str, params: &Value, input: &Image, mask: Option<&Image>) -> Result<OpOutput> {
    apply_op_multi(op, params, &[input], mask)
}

/// Apply an op to any number of inputs (`mask.combine@1` takes two).
pub fn apply_op_multi(op: &str, params: &Value, inputs: &[&Image], mask: Option<&Image>) -> Result<OpOutput> {
    let d = find(op)?;
    if inputs.len() != d.inputs {
        return Err(PostError::InvalidInput(format!("{op} takes {} input(s), got {}", d.inputs, inputs.len())));
    }
    let mut out = (d.run)(params, inputs)?;
    if let Some(m) = mask
        && !d.produces_mask
    {
        let original = inputs[0];
        if out.image.width() == original.width()
            && out.image.height() == original.height()
            && out.image.channels() == original.channels()
        {
            blend_with_mask(original, &mut out.image, m)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn registry_is_complete_and_examples_parse() {
        let names: Vec<String> = list_ops().into_iter().map(|o| o.name).collect();
        for want in [
            "background.poly@1",
            "background.rbf@1",
            "stretch.mtf@1",
            "stretch.autostf@1",
            "stretch.arcsinh@1",
            "stretch.ghs@1",
            "curves@1",
            "levels@1",
            "denoise.starlet@1",
            "deconvolve.rl@1",
            "mask.luminance@1",
            "mask.stars@1",
            "color.neutralize@1",
            "color.white_balance_stars@1",
            "color.saturation@1",
            "color.scnr@1",
            "stars.remove@1",
            "stars.recombine@1",
            "stars.reduce@1",
        ] {
            assert!(names.iter().any(|n| n == want), "{want} missing");
        }
        for info in list_ops() {
            // The example round-trips through the canonical form unchanged.
            let c = canonical_params(&info.name, &info.params_schema_example).unwrap();
            assert_eq!(c, info.params_schema_example, "{}", info.name);
            assert_eq!(canonical_params(&info.name, &Value::Null).unwrap(), c);
        }
    }

    #[test]
    fn dispatch_errors_and_mask_blend() {
        let img = Image::from_planar(4, 1, 1, vec![0.1, 0.2, 0.3, 0.4]).unwrap();
        assert!(matches!(apply_op("nope@1", &json!({}), &img, None), Err(PostError::UnknownOp(_))));
        assert!(matches!(
            apply_op("levels@1", &json!({"gamma2": 1}), &img, None),
            Err(PostError::InvalidParams { .. })
        ));
        let mask = Image::from_planar(4, 1, 1, vec![0.0, 1.0, 0.5, 1.0]).unwrap();
        let out = apply_op("levels@1", &json!({"black": 0.1, "white": 0.5}), &img, Some(&mask)).unwrap();
        assert_eq!(out.image.data()[0], 0.1);
        assert!((out.image.data()[1] - 0.25).abs() < 1e-6);
        assert!((out.image.data()[2] - 0.5 * (0.3 + 0.5)).abs() < 1e-6);
        let m = apply_op("mask.luminance@1", &json!({"low": 0.25}), &img, Some(&mask)).unwrap();
        assert_eq!(m.image.channels(), 1);
        let inv = apply_op_multi("mask.combine@1", &json!({"mode": "min"}), &[&mask, &img], None).unwrap();
        assert_eq!(inv.image.data()[0], 0.0);
        assert!(apply_op("mask.combine@1", &json!({}), &img, None).is_err());
    }

    #[test]
    fn star_ops_round_trip_through_a_recipe() {
        use crate::recipe::{RECIPE_SCHEMA, Recipe, RecipeNode, run_recipe};
        let sc = crate::starless::tests::scene(128, 96, 1, 3.0, 0.002, 4);
        let node = |id: &str, op: &str, inputs: &[&str], params: Value| RecipeNode {
            id: id.into(),
            op: op.into(),
            inputs: inputs.iter().map(|s| s.to_string()).collect(),
            mask: None,
            params,
        };
        let recipe = Recipe {
            schema: RECIPE_SCHEMA.into(),
            inputs: Default::default(),
            nodes: vec![
                node("rm", "stars.remove@1", &["img"], json!({})),
                node("small", "stars.reduce@1", &["rm:stars"], json!({"size": 0.6})),
                node("back", "stars.recombine@1", &["rm", "rm:stars"], json!({})),
                node("reduced", "stars.recombine@1", &["rm", "small"], json!({"amount": 0.8})),
            ],
            output: "back".into(),
        };
        let mut inputs = std::collections::HashMap::new();
        inputs.insert("img".to_string(), sc.observed.clone());
        let out = run_recipe(&recipe, &inputs).unwrap();
        for (a, b) in out["back"].data().iter().zip(sc.observed.data()) {
            assert!((a - b).abs() < 1e-6);
        }
        let sum = |im: &Image| im.data().iter().map(|v| f64::from(*v)).sum::<f64>();
        assert!(sum(&out["reduced"]) < sum(&sc.observed));
        assert!(sum(&out["reduced"]) > sum(&out["rm"]));
        assert!(apply_op("stars.remove@1", &json!({"mask_scale": 0}), &sc.observed, None).is_err());
        assert!(apply_op("stars.remove@1", &json!({"tile": 64, "overlap": 32}), &sc.observed, None).is_err());
    }
}
