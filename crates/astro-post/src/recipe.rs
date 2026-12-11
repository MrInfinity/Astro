//! Recipes: versioned JSON DAGs of ops (DESIGN §2.3) with a content-addressed cache.
//!
//! ```json
//! { "schema": "astro-app/recipe@1",
//!   "inputs": { "stack": "projects/m42/stacks/2026-12-20a/stack.xisf" },
//!   "nodes": [ { "id": "bg", "op": "background.poly@1", "in": ["stack"], "params": { "degree": 3 } },
//!              { "id": "st", "op": "stretch.ghs@1", "in": ["bg"], "mask": "m", "params": { "D": 6.0 } } ],
//!   "output": "st" }
//! ```
//!
//! References in `in` / `mask` name a recipe input, a node id, or an auxiliary product of a
//! node as `id:name` (e.g. `bg:model`). Nodes are evaluated in dependency order (Kahn's
//! algorithm; cycles and unknown references are errors). Each node's result is cached under
//! `BLAKE3(op@version, canonical params, input hashes, mask hash)`, where image hashes are
//! BLAKE3 of the dimensions and samples; changing only the last node therefore recomputes
//! only the last node when the same [`RecipeCache`] is reused.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use astro_core::Image;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ops::{OpOutput, apply_op_multi, canonical_params, op_input_count};
use crate::{PostError, Result};

/// Schema identifier of version-1 recipes.
pub const RECIPE_SCHEMA: &str = "astro-app/recipe@1";

/// A processing recipe.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recipe {
    pub schema: String,
    /// Input name → source path (informational here; images are passed in by name).
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    pub nodes: Vec<RecipeNode>,
    /// Reference (node id, input name or `id:aux`) of the final result.
    pub output: String,
}

/// One node of a recipe.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecipeNode {
    pub id: String,
    pub op: String,
    #[serde(rename = "in")]
    pub inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<String>,
    #[serde(default)]
    pub params: Value,
}

type Hash = [u8; 32];

/// Content hash of an image (dimensions + samples).
pub fn image_hash(img: &Image) -> Hash {
    let mut h = blake3::Hasher::new();
    h.update(b"astro-post/image/v1");
    for d in [img.width(), img.height(), img.channels()] {
        h.update(&(d as u64).to_le_bytes());
    }
    let mut buf = Vec::with_capacity(4 * 65_536);
    for chunk in img.data().chunks(65_536) {
        buf.clear();
        for v in chunk {
            buf.extend_from_slice(&v.to_bits().to_le_bytes());
        }
        h.update(&buf);
    }
    *h.finalize().as_bytes()
}

/// In-memory cache of node results keyed by content hash, with LRU eviction by size.
#[derive(Debug)]
pub struct RecipeCache {
    entries: HashMap<Hash, (Arc<OpOutput>, u64)>,
    capacity_bytes: usize,
    used_bytes: usize,
    clock: u64,
    /// Node evaluations served from the cache.
    pub hits: u64,
    /// Node evaluations computed.
    pub misses: u64,
}

impl Default for RecipeCache {
    fn default() -> Self {
        Self::new(4 << 30)
    }
}

fn output_bytes(o: &OpOutput) -> usize {
    4 * (o.image.data().len() + o.aux.iter().map(|a| a.1.data().len()).sum::<usize>())
}

impl RecipeCache {
    /// A cache holding at most `capacity_bytes` of pixel data.
    pub fn new(capacity_bytes: usize) -> Self {
        Self { entries: HashMap::new(), capacity_bytes, used_bytes: 0, clock: 0, hits: 0, misses: 0 }
    }

    fn get(&mut self, k: &Hash) -> Option<Arc<OpOutput>> {
        self.clock += 1;
        let clock = self.clock;
        self.entries.get_mut(k).map(|e| {
            e.1 = clock;
            e.0.clone()
        })
    }

    fn insert(&mut self, k: Hash, v: Arc<OpOutput>) {
        let size = output_bytes(&v);
        if size > self.capacity_bytes {
            return;
        }
        while self.used_bytes + size > self.capacity_bytes {
            let Some((&old, _)) = self.entries.iter().min_by_key(|e| e.1.1) else { break };
            if let Some((o, _)) = self.entries.remove(&old) {
                self.used_bytes -= output_bytes(&o);
            }
        }
        self.clock += 1;
        if let Some((o, _)) = self.entries.insert(k, (v, self.clock)) {
            self.used_bytes -= output_bytes(&o);
        }
        self.used_bytes += size;
    }

    /// Number of cached node results.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drop everything.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.used_bytes = 0;
    }
}

/// Evaluate a recipe with a fresh cache. Returns every node result by id, auxiliary
/// products as `id:name`, and the inputs by name; `result[&recipe.output]` is the final image.
pub fn run_recipe(recipe: &Recipe, inputs: &HashMap<String, Image>) -> Result<HashMap<String, Image>> {
    run_recipe_cached(recipe, inputs, &mut RecipeCache::default())
}

/// Evaluate a recipe, reusing (and filling) `cache`.
pub fn run_recipe_cached(
    recipe: &Recipe,
    inputs: &HashMap<String, Image>,
    cache: &mut RecipeCache,
) -> Result<HashMap<String, Image>> {
    if recipe.schema != RECIPE_SCHEMA {
        return Err(PostError::Recipe(format!("unsupported schema `{}` (expected {RECIPE_SCHEMA})", recipe.schema)));
    }
    for name in recipe.inputs.keys() {
        if !inputs.contains_key(name) {
            return Err(PostError::Recipe(format!("input `{name}` was not provided")));
        }
    }
    let input_names: Vec<&String> =
        inputs.keys().filter(|k| recipe.inputs.is_empty() || recipe.inputs.contains_key(*k)).collect();
    let mut index: HashMap<&str, usize> = HashMap::new();
    for (i, n) in recipe.nodes.iter().enumerate() {
        if n.id.is_empty() || n.id.contains(':') {
            return Err(PostError::Recipe(format!("invalid node id `{}`", n.id)));
        }
        if index.insert(&n.id, i).is_some() || input_names.iter().any(|k| **k == n.id) {
            return Err(PostError::Recipe(format!("duplicate id `{}`", n.id)));
        }
        let want = op_input_count(&n.op)?;
        if n.inputs.len() != want {
            return Err(PostError::Recipe(format!("node `{}`: {} takes {want} input(s)", n.id, n.op)));
        }
    }
    // Resolve a reference to (node index or None for a recipe input).
    let node_of = |r: &str| -> Result<Option<usize>> {
        let base = r.split(':').next().unwrap_or(r);
        if let Some(&i) = index.get(base) {
            return Ok(Some(i));
        }
        if !r.contains(':') && input_names.iter().any(|k| *k == r) {
            return Ok(None);
        }
        Err(PostError::Recipe(format!("unknown reference `{r}`")))
    };
    // Kahn's algorithm.
    let n = recipe.nodes.len();
    let mut indeg = vec![0usize; n];
    let mut users: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, node) in recipe.nodes.iter().enumerate() {
        for r in node.inputs.iter().chain(node.mask.iter()) {
            if let Some(dep) = node_of(r)? {
                indeg[i] += 1;
                users[dep].push(i);
            }
        }
    }
    node_of(&recipe.output)?;
    let mut queue: VecDeque<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    let mut order = Vec::with_capacity(n);
    while let Some(i) = queue.pop_front() {
        order.push(i);
        for &u in &users[i] {
            indeg[u] -= 1;
            if indeg[u] == 0 {
                queue.push_back(u);
            }
        }
    }
    if order.len() != n {
        return Err(PostError::Recipe("the node graph has a cycle".into()));
    }

    // Values: reference → (image, hash).
    let mut values: HashMap<String, (Image, Hash)> = HashMap::new();
    for name in &input_names {
        let img = &inputs[*name];
        values.insert((*name).clone(), (img.clone(), image_hash(img)));
    }
    for i in order {
        let node = &recipe.nodes[i];
        let lookup = |r: &str| -> Result<&(Image, Hash)> {
            values.get(r).ok_or_else(|| PostError::Recipe(format!("node `{}`: `{r}` has no value", node.id)))
        };
        let params = canonical_params(&node.op, &node.params)?;
        let mut h = blake3::Hasher::new();
        h.update(b"astro-post/node/v1\0");
        h.update(node.op.as_bytes());
        h.update(b"\0");
        h.update(serde_json::to_string(&params).expect("JSON values serialize").as_bytes());
        for r in &node.inputs {
            h.update(&lookup(r)?.1);
        }
        match &node.mask {
            Some(m) => h.update(&lookup(m)?.1),
            None => h.update(&[0u8; 32]),
        };
        let key = *h.finalize().as_bytes();
        let out = match cache.get(&key) {
            Some(o) => {
                cache.hits += 1;
                o
            }
            None => {
                cache.misses += 1;
                let imgs: Vec<&Image> = node.inputs.iter().map(|r| lookup(r).map(|v| &v.0)).collect::<Result<_>>()?;
                let mask = node.mask.as_deref().map(|m| lookup(m).map(|v| &v.0)).transpose()?;
                let o = Arc::new(apply_op_multi(&node.op, &params, &imgs, mask).map_err(|e| match e {
                    PostError::InvalidInput(m) => PostError::InvalidInput(format!("node `{}`: {m}", node.id)),
                    other => other,
                })?);
                cache.insert(key, o.clone());
                o
            }
        };
        for (name, img) in &out.aux {
            let mut ah = blake3::Hasher::new();
            ah.update(&key);
            ah.update(name.as_bytes());
            values.insert(format!("{}:{name}", node.id), (img.clone(), *ah.finalize().as_bytes()));
        }
        values.insert(node.id.clone(), (out.image.clone(), key));
    }
    Ok(values.into_iter().map(|(k, v)| (k, v.0)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn recipe(v: Value) -> Recipe {
        serde_json::from_value(v).unwrap()
    }

    fn input() -> HashMap<String, Image> {
        let (w, h) = (96, 64);
        let data: Vec<f32> = (0..w * h * 3)
            .map(|i| 0.05 + 0.02 * ((i % w) as f32 / w as f32) + 1e-4 * ((i * 7919) % 13) as f32)
            .collect();
        HashMap::from([("stack".to_string(), Image::from_planar(w, h, 3, data).unwrap())])
    }

    #[test]
    fn design_example_shape_runs_and_caches() {
        let mut r = recipe(json!({
            "schema": "astro-app/recipe@1",
            "inputs": { "stack": "projects/m42/stacks/2026-12-20a/stack.xisf" },
            "nodes": [
                { "id": "st",   "op": "stretch.ghs@1",     "in": ["nr"],    "params": { "D": 6.0, "b": 2.0, "SP": 0.02 } },
                { "id": "bg",   "op": "background.poly@1", "in": ["stack"], "params": { "degree": 2, "grid": 8 } },
                { "id": "mask", "op": "mask.luminance@1",  "in": ["bg"],    "params": { "low": 0.1, "high": 0.9 } },
                { "id": "nr",   "op": "denoise.starlet@1", "in": ["bg"],    "mask": "mask", "params": { "layers": 4 } }
            ],
            "output": "st"
        }));
        let ins = input();
        let mut cache = RecipeCache::default();
        let out = run_recipe_cached(&r, &ins, &mut cache).unwrap();
        assert!(out.contains_key("st") && out.contains_key("bg:model") && out.contains_key("stack"));
        assert_eq!(out[&r.output].channels(), 3);
        assert_eq!((cache.hits, cache.misses), (0, 4));
        // Same recipe: all hits. Change only the last node: one recompute.
        run_recipe_cached(&r, &ins, &mut cache).unwrap();
        assert_eq!((cache.hits, cache.misses), (4, 4));
        r.nodes[0].params = json!({ "D": 5.0, "b": 2.0, "SP": 0.02 });
        run_recipe_cached(&r, &ins, &mut cache).unwrap();
        assert_eq!((cache.hits, cache.misses), (7, 5));
        // Equivalent spelling of default parameters hits the cache.
        r.nodes[1].params = json!({ "degree": 2, "grid": 8, "tolerance": 3.0 });
        run_recipe_cached(&r, &ins, &mut cache).unwrap();
        assert_eq!(cache.misses, 5);
        // Round trip through JSON keeps the schema.
        let back: Recipe = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn recipe_errors() {
        let ins = input();
        let base = json!({"schema": "astro-app/recipe@1", "inputs": {"stack": "x"}, "output": "a"});
        let with = |nodes: Value| {
            let mut v = base.clone();
            v["nodes"] = nodes;
            recipe(v)
        };
        let cyc = with(json!([
            {"id": "a", "op": "levels@1", "in": ["b"]},
            {"id": "b", "op": "levels@1", "in": ["a"]}
        ]));
        assert!(matches!(run_recipe(&cyc, &ins), Err(PostError::Recipe(_))));
        let unknown = with(json!([{"id": "a", "op": "levels@1", "in": ["nope"]}]));
        assert!(matches!(run_recipe(&unknown, &ins), Err(PostError::Recipe(_))));
        let badop = with(json!([{"id": "a", "op": "levels@9", "in": ["stack"]}]));
        assert!(matches!(run_recipe(&badop, &ins), Err(PostError::UnknownOp(_))));
        let dup = with(
            json!([{"id": "a", "op": "levels@1", "in": ["stack"]}, {"id": "a", "op": "levels@1", "in": ["stack"]}]),
        );
        assert!(run_recipe(&dup, &ins).is_err());
        let mut schema = with(json!([{"id": "a", "op": "levels@1", "in": ["stack"]}]));
        assert!(run_recipe(&schema, &ins).is_ok());
        schema.schema = "astro-app/recipe@2".into();
        assert!(run_recipe(&schema, &ins).is_err());
        assert!(run_recipe(&with(json!([{"id": "a", "op": "levels@1", "in": ["stack"]}])), &HashMap::new()).is_err());
    }

    #[test]
    fn cache_evicts_lru() {
        let mut c = RecipeCache::new(3 * 4 * 100);
        let o =
            |v: f32| Arc::new(OpOutput { image: Image::from_planar(10, 10, 1, vec![v; 100]).unwrap(), aux: vec![] });
        for k in 0..4u8 {
            c.insert([k; 32], o(f32::from(k)));
        }
        assert_eq!(c.len(), 3);
        assert!(c.get(&[0; 32]).is_none() && c.get(&[3; 32]).is_some());
    }
}
