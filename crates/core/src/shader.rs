//! Wallpaper Engine's shader dialect: GLSL with HLSL names, `#include`s, `[COMBO]` switches and
//! JSON-annotated uniforms. This turns it into plain GLSL; the renderer adds `#version`.

use std::collections::{BTreeMap, HashSet};
use std::io;

use serde_json::Value;

use crate::pkg::invalid;

mod hlsl;

/// HLSL names WE shaders use, mapped to GLSL.
const PRELUDE: &str = "#define GLSL 1
#define mul(x, y) ((y) * (x))
#define frac fract
#define saturate(x) clamp(x, 0.0, 1.0)
#define lerp mix
#define CAST2(x) vec2(x)
#define CAST3(x) vec3(x)
#define CAST4(x) vec4(x)
#define CAST3X3(x) mat3(x)
#define texSample2D texture2D
#define texSample2DLod textureLod
#define sampler2DComparison sampler2DShadow
#define atan2 atan
#define ddx dFdx
#define ddy(x) dFdy(-(x))
#define fmod(x, y) ((x) - (y) * trunc((x) / (y)))
#define log10(x) (log2(x) * 0.30102999566)
#define float2 vec2
#define float3 vec3
#define float4 vec4
// HLSL takes a scalar on either side; GLSL only matching types for pow.
#define pow(x, y) pow((x) + (y) * 0.0, (y) + (x) * 0.0)
";

/// How many point lights lit materials take: the size of `LIGHTING_V1`'s arrays.
pub const MAX_LIGHTS: usize = 4;

/// What WE generates for `#require LightingV1`, which its assets don't ship: the scene's point
/// lights through `common_pbr_2.h`, which lit shaders include before it. The renderer sets the
/// `k_Light` uniforms from the scene's lights; falloff is radius, then exponent.
const LIGHTING_V1: &str = "uniform int k_LightCount;
uniform vec3 k_LightOrigin[4];
uniform vec3 k_LightColor[4];
uniform vec2 k_LightFalloff[4];
vec3 PerformLighting_V1(vec3 worldPos, vec3 albedo, vec3 normal, vec3 viewDir, vec3 specularTint,
        vec3 baseReflectance, float roughness, float metallic) {
    vec3 sum = vec3(0.0);
    for (int i = 0; i < k_LightCount; i++) {
        sum += ComputePBRLightShadow(normal, k_LightOrigin[i] - worldPos, viewDir, albedo,
            k_LightColor[i], k_LightFalloff[i].x, k_LightFalloff[i].y, specularTint,
            baseReflectance, roughness, metallic, 1.0);
    }
    return sum;
}";

/// A vertex and fragment shader pair with its includes inlined.
pub struct Source {
    pub vertex: String,
    pub fragment: String,
}

/// A `uniform` line that carries a JSON annotation.
#[derive(Debug, Clone, PartialEq)]
pub struct Uniform {
    pub ty: String,
    pub name: String,
    pub meta: Value,
}

impl Source {
    /// Reads `shaders/<name>.vert` and `.frag`. `read` takes a path relative to a shaders folder.
    pub fn load(name: &str, read: &dyn Fn(&str) -> Option<String>) -> io::Result<Self> {
        let stage = |ext| {
            let file = format!("{name}.{ext}");
            let src = read(&file).ok_or_else(|| invalid(&format!("shader {file} is missing")))?;
            let src = inline_includes(&src, read, &mut HashSet::new(), 0)?;
            Ok::<_, io::Error>(hoist_samplers(&drop_stray_endifs(&src)))
        };
        let vertex = stage("vert")?;
        let fragment = hlsl::varyings(&vertex, &stage("frag")?);
        Ok(Self {
            vertex: hlsl::fix(&vertex),
            fragment: hlsl::fix(&fragment),
        })
    }

    /// The `[COMBO]` switches both stages declare, with their defaults.
    pub fn combos(&self) -> BTreeMap<String, i64> {
        self.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l.split_once("[COMBO]")?.1).ok())
            .filter_map(|c| {
                Some((
                    c["combo"].as_str()?.to_owned(),
                    c["default"].as_i64().unwrap_or(0),
                ))
            })
            .collect()
    }

    /// Annotated uniforms of both stages; the first declaration of a name wins.
    pub fn uniforms(&self) -> Vec<Uniform> {
        let mut seen = HashSet::new();
        self.lines()
            .filter_map(annotated_uniform)
            .filter(|u| seen.insert(u.name.clone()))
            .collect()
    }

    /// Both stages as GLSL bodies with `combos` defined, ready for a `#version` line.
    pub fn finish(&self, combos: &BTreeMap<String, i64>) -> (String, String) {
        let defines: String = combos
            .iter()
            .map(|(k, v)| format!("#define {k} {v}\n"))
            .collect();
        let helpers = &*hlsl::HELPERS;
        let stage = |src: &str| format!("{defines}{PRELUDE}{helpers}{src}");
        (stage(&self.vertex), stage(&self.fragment))
    }

    fn lines(&self) -> impl Iterator<Item = &str> {
        self.vertex.lines().chain(self.fragment.lines())
    }
}

/// Inlines `#include "x"` once per stage; WE headers have no include guards.
fn inline_includes(
    src: &str,
    read: &dyn Fn(&str) -> Option<String>,
    seen: &mut HashSet<String>,
    depth: u32,
) -> io::Result<String> {
    if depth > 16 {
        return Err(invalid("shader includes nest too deep"));
    }
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let include = line
            .trim()
            .strip_prefix("#include")
            .map(|rest| rest.trim().trim_matches('"'));
        match include {
            Some(name) if seen.insert(name.to_owned()) => {
                let inner = read(name)
                    .ok_or_else(|| invalid(&format!("shader include {name} is missing")))?;
                out += &inline_includes(&inner, read, seen, depth + 1)?;
            }
            Some(_) => {}
            // WE generates the code `#require` names itself; it isn't in the assets.
            None if line.trim() == "#require LightingV1" => out += LIGHTING_V1,
            None if line.trim().starts_with("#require") => {}
            None => out += line,
        }
        out.push('\n');
    }
    Ok(out)
}

/// Drops `#endif`s that close nothing, which WE's compiler lets through.
fn drop_stray_endifs(src: &str) -> String {
    let mut depth = 0u32;
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let directive = line.trim_start().strip_prefix('#').map(str::trim_start);
        match directive {
            Some(d) if d.starts_with("if") => depth += 1,
            Some(d) if d.starts_with("endif") && depth == 0 => continue,
            Some(d) if d.starts_with("endif") => depth -= 1,
            _ => {}
        }
        out += line;
        out.push('\n');
    }
    out
}

/// Moves sampler declarations to the top: shaders declare them after the includes whose
/// functions sample them. Declarations inside `#if` blocks move out too, which is harmless.
fn hoist_samplers(src: &str) -> String {
    let mut seen = HashSet::new();
    let (mut top, mut rest) = (String::new(), String::new());
    for line in src.lines() {
        let sampler = annotated_uniform(line)
            .or_else(|| plain_uniform(line))
            .filter(|u| u.ty.starts_with("sampler"));
        let out = match sampler {
            Some(u) if !seen.insert(u.name.clone()) => continue,
            Some(_) => &mut top,
            None => &mut rest,
        };
        *out += line;
        out.push('\n');
    }
    top + &rest
}

/// `uniform lowp vec3 g_Tint;`, and what follows the `;`.
fn uniform_decl(line: &str) -> Option<(Uniform, &str)> {
    let (decl, rest) = line.trim().strip_prefix("uniform ")?.split_once(';')?;
    let mut words = decl
        .split_whitespace()
        .filter(|w| !matches!(*w, "lowp" | "mediump" | "highp"));
    let ty = words.next()?.to_owned();
    let name = words.next()?.to_owned();
    let meta = Value::Null;
    Some((Uniform { ty, name, meta }, rest))
}

fn plain_uniform(line: &str) -> Option<Uniform> {
    uniform_decl(line).map(|(u, _)| u)
}

/// `uniform vec2 g_Bounds; // {"material":"bounds","default":"0 1"}`
fn annotated_uniform(line: &str) -> Option<Uniform> {
    let (u, rest) = uniform_decl(line)?;
    let meta = serde_json::from_str(rest.trim().strip_prefix("//")?.trim()).ok()?;
    Some(Uniform { meta, ..u })
}

/// Number of floats a uniform of this GLSL type takes, for the types annotations use.
pub fn float_count(ty: &str) -> Option<usize> {
    Some(match ty {
        "float" | "int" | "bool" => 1,
        "vec2" => 2,
        "vec3" => 3,
        "vec4" => 4,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(name: &str) -> Option<String> {
        Some(
            match name {
                "fx.vert" => "#include \"common.h\"\n#require Other\nvoid main() {}",
                "fx.frag" => {
                    "// [COMBO] {\"material\":\"m\",\"combo\":\"NOISE\",\"type\":\"options\",\"default\":1}\n\
                     #include \"common.h\"\n#include \"extra.h\"\n\
                     uniform lowp float g_Speed; // {\"material\":\"speed\",\"default\":1}\n\
                     uniform float g_Time;\n\
                     uniform sampler2D g_Texture1; // {\"default\":\"util/noflow\",\"combo\":\"MASK\"}\n\
                     #if MASK\nuniform sampler2D g_Texture1;\n#endif\n#endif\n\
                     #require LightingV1\nvoid main() {}"
                }
                "common.h" => "float shared;",
                "extra.h" => "#include \"common.h\"\nfloat extra;",
                _ => return None,
            }
            .to_owned(),
        )
    }

    #[test]
    fn loads_dialect() {
        let s = Source::load("fx", &files).unwrap();
        // common.h is inlined once per stage, even when extra.h includes it again.
        assert_eq!(s.fragment.matches("float shared;").count(), 1);
        assert_eq!(s.vertex.matches("float shared;").count(), 1);
        assert!(!s.vertex.contains("#require"));
        assert!(s.fragment.contains("vec3 PerformLighting_V1("));
        // Samplers come before the included code that uses them, declared once.
        assert!(s.fragment.starts_with("uniform sampler2D g_Texture1;"));
        assert_eq!(s.fragment.matches("sampler2D g_Texture1").count(), 1);
        assert_eq!(
            s.fragment.matches("#endif").count(),
            1,
            "the stray #endif goes"
        );
        assert_eq!(s.combos(), BTreeMap::from([("NOISE".into(), 1)]));
        let u = s.uniforms();
        assert_eq!(u.len(), 2, "g_Time has no annotation");
        let by = |n: &str| u.iter().find(|u| u.name == n).unwrap();
        assert_eq!(by("g_Speed").ty, "float");
        assert_eq!(by("g_Texture1").meta["combo"], "MASK");
        let (_, frag) = s.finish(&BTreeMap::from([("MASK".into(), 1)]));
        assert!(frag.starts_with("#define MASK 1\n#define GLSL 1\n"));
        assert!(Source::load("missing", &files).is_err());
    }
}
