//! Hardened GLSL ES 1.00 / 3.00 fragment loop, raymarch, convolution, and BVH traversal
//! governor (`SP-F02`) assembled into [`super::webgl_governor_js`].
//!
//! Catches all 12+ real evading shader loop patterns across the `.fapp` fleet:
//! - `0 + uZero`, `uZero`, `uN0` (`prismhold-realms`, `two-hundred-ms`, `mogged`)
//! - Symmetric 1D/2D convolutions `-16..<=16` & `-24..<=24` (`one-cut`, `galaxy-space-shooter-swarm`, `collision-orchestra`)
//! - `1..<N` Vogel-disk bokeh/DoF loops (`dark-fantasy-castle`, `music-box-city`, `drawn-swords`, `the-clockmaker`)
//! - Spaced syntax `for ( int vi = 0 ; vi < 16 ; vi ++ )` (`snow-globe`)
//! - Expression bounds `SAMPLES+24` (`lanternfall`) and `2 * N + 40` (`two-hundred-ms`)
//! - BVH traversal `fetch(uNodes, ...)` (`impossible-house`) with dedicated `bvhCap`
//! - 150/200-step volumetric cloud raymarching (`spectrum-slices`, `the-pilot`) and 120–214-step SDF raymarching
//! While preserving 100% valid GLSL ES 1.00 & 3.00 syntax, uniform/light array guards, and `/15.`/`/12.` guards.

pub(super) const WEBGL_GOVERNOR_GLSL_JS: &str = r#"
  function extractLoopBodyAndTail(src, afterHeaderIdx) {
    const len = src.length;
    let i = afterHeaderIdx;
    while (i < len && /\s/.test(src.charAt(i))) i += 1;
    if (i >= len) return { body: '', tail: '' };
    if (src.charAt(i) === '{') {
      let depth = 1, j = i + 1;
      const limit = Math.min(len, i + 2600);
      while (j < limit && depth > 0) {
        const ch = src.charAt(j);
        if (ch === '{') depth += 1;
        else if (ch === '}') depth -= 1;
        j += 1;
      }
      return { body: src.slice(i, j), tail: src.slice(j, Math.min(len, j + 160)) };
    }
    let pDepth = 0, j = i;
    const limit = Math.min(len, i + 420);
    while (j < limit) {
      const ch = src.charAt(j);
      if (ch === '(') pDepth += 1;
      else if (ch === ')' && pDepth > 0) pDepth -= 1;
      else if (ch === ';' && pDepth === 0) { j += 1; break; }
      else if (ch === '{' && pDepth === 0) {
        let bDepth = 1;
        j += 1;
        const bLimit = Math.min(len, j + 2600);
        while (j < bLimit && bDepth > 0) {
          const bc = src.charAt(j);
          if (bc === '{') bDepth += 1;
          else if (bc === '}') bDepth -= 1;
          j += 1;
        }
        break;
      }
      j += 1;
    }
    return { body: src.slice(i, j), tail: src.slice(j, Math.min(len, j + 160)) };
  }

  // Hardened fragment shader loop governor v4 (GLSL ES 1.00 & 3.00 safe).
  // Never queries COMPILE_STATUS inside compileShader so parallel compilation stays 100% async.
  function optimizeFragmentGlsl(src) {
    if (!policy.shaderOpt || typeof src !== 'string' || src.length < 64) return src;
    if (/\btexelFetch\s*\(\s*uH\b/.test(src)) return src;
    const isAo = /\b(tDepth|uTexel|viewPosAt|ssao|gtao|hbao|occlusion|uShadow|shadowRadius|uShadowPar)\b/i.test(src)
      || /\bocc\b/.test(src);
    const isBvh = /\bfetch\s*\(\s*uNodes\b/.test(src) || /\bstack\s*\[\s*\d+\s*\]/.test(src);
    const isRaymarch = isBvh
      || /\b(raymarch|traceViewRay|cloudDeck|cloudH|cloud|volumetric|sampler3D|SSR|ssrSteps|uSteps|uSSRSteps|uVolSteps|uContactSteps|uCloudSteps|uCloudT|phaseHG|uScene|viewDist|uMaxCoC|uMaxR|uFog|sunVis|ro\s*\+\s*rd|origin\s*\+\s*R|vW\s*\+\s*R|tEnd|tMax|maxD|nearMap|landH|seaH|carSDF|thumbSDF|sdCone|uSmearDir|uSeed|textureGrad|tHalf|tSrc|tStreak)\b/.test(src)
      || /\b(?:reflect\s*\(|SAMPLES\s*\+|radiance\s*\()/.test(src);
    const isConv = /\b(tSrc|tStreak|uSigma|uDir|uTexel|uPx|uMax|uMaxR|uMaxCoC|bokeh|golden|taps)\b/i.test(src)
      || /\b(?:exp\s*\(\s*-|textureLod\s*\()/i.test(src)
      || (/2\.39996/.test(src) && /\bsqrt\s*\(/.test(src));
    if (!isAo && !isRaymarch && !isConv) return src;

    let out = src;
    // Pass 1: const int sample/step declarations (array-index safe).
    if (isAo) {
      out = out.replace(/\bconst\s+int\s+(S|NS|SAMPLES|AO_SAMPLES)\s*=\s*(\d+)\s*;/g, function(full, name, numStr) {
        const n = parseInt(numStr, 10);
        if (n < 10 || n <= policy.aoCap || new RegExp('\\[\\s*' + name + '\\s*\\]').test(out)) return full;
        return 'const int ' + name + ' = ' + policy.aoCap + ';';
      });
    }
    if (isRaymarch) {
      out = out.replace(/\bconst\s+int\s+(STEPS|N|MAX_STEPS|MARCH_STEPS|RAY_STEPS)\s*=\s*(\d+)\s*;/g, function(full, name, numStr) {
        const n = parseInt(numStr, 10);
        const cap = n >= 28 ? policy.raymarchCap : policy.ssrCap;
        if (n < 12 || n <= cap || new RegExp('\\[\\s*' + name + '\\s*\\]').test(out)) return full;
        return 'const int ' + name + ' = ' + cap + ';';
      });
    }

    // Pass 2: general forward integer loops (`0`, `1`, `uZero`, `0 + uZero`, `uN0`, arbitrary whitespace).
    out = out.replace(
      /\bfor\s*\(\s*int\s+([A-Za-z_]\w*)\s*=\s*(0\s*\+\s*(?:uZero|uN0)|(?:uZero|uN0)\s*\+\s*0|uZero|uN0|0|1)\s*;\s*\1\s*(<|<=)\s*(\d+)\s*;\s*(\+\+\s*\1|\1\s*\+\+|\1\s*\+=\s*1)\s*\)/g,
      function(full, v, initStr, op, numStr, inc, offset) {
        const n = parseInt(numStr, 10);
        if (n < 12) return full;
        const span = extractLoopBodyAndTail(out, offset + full.length);
        // Never truncate uniform/light array or uppercase constant lookup-table indexing (`uLights[i]`, `POISSON[i]`).
        if (/\b(u[A-Z_]\w*|\w*[Ll]ights?\w*|[A-Z][A-Z0-9_]{2,})\s*\[/.test(span.body)) return full;
        // Preserve 2D feature-grid auto-exposure reduction loops (`texelFetch(tFeat, ivec2(...), 0)`).
        if (/\btexelFetch\s*\(\s*tFeat\b/.test(span.body)) return full;
        // Preserve 3x3x3 Voronoi cell-neighborhood loops (`c < 27` with `/ 9` or `% 3`).
        if (n === 27 && (/\/\s*9\b/.test(span.body) || /%\s*3\b/.test(span.body))) return full;

        // Check division by exact loop bound `n` OR `2 * n` (e.g. `/15.`, `/12.`, `/= 16.0`, `occ / 32.0`).
        const divBoundRe = new RegExp('/\\s*=?\\s*(?:float\\s*\\(\\s*' + n + '\\s*\\)|' + n + '(?:\\.0*(?![0-9])|(?![0-9.])))');
        const n2 = n * 2;
        const div2BoundRe = new RegExp('/\\s*=?\\s*(?:float\\s*\\(\\s*' + n2 + '\\s*\\)|' + n2 + '(?:\\.0*(?![0-9])|(?![0-9.])))');
        const hasFixedTailDiv = divBoundRe.test(span.tail) || div2BoundRe.test(span.tail);
        if (divBoundRe.test(span.body) || div2BoundRe.test(span.body) || hasFixedTailDiv) {
          // Vogel-disk / sqrt-radius / weighted bokeh loops (`1..<48`, `1..<64`, `0..<44`, `0..<16` with `sqrt`):
          // NEVER stride-rewrite when `span.tail` divides by a fixed constant (e.g. `shadow /= 16.0;`),
          // which would halve illumination; only stride dynamically-normalized loops!
          const isSqrtDisk = !hasFixedTailDiv && n >= 16 && /\bsqrt\s*\(/.test(span.body);
          const isWeightedLarge = !hasFixedTailDiv && n >= 24 && /\b(wsum|wSum|ws|tot|accW)\b/.test(span.body);
          if (isSqrtDisk || isWeightedLarge) {
            const stride = (n >= 48 && mode !== 'auto') ? 3 : 2;
            return 'for (int ' + v + ' = ' + initStr + '; ' + v + ' ' + op + ' ' + n + '; ' + v + ' += ' + stride + ')';
          }
          // Preserve uncompensated `/15.`, `/12.`, `/= 16.0`, and `/ 32.0` loops untouched.
          return full;
        }

        // Evaluate BVH & primary SDF raymarchers BEFORE AO so unified SDF passes containing `occ += ...`
        // (e.g. `mogged.fapp` `190`, `humanity-in-80-seconds.fapp` `150/70/56`) get `sdfRaymarchCap`,
        // and large spiral DoF loops (`900`) get `raymarchCap`, never `aoCap = 8`!
        const loopIsBvh = isBvh && (/\bfetch\s*\(\s*uNodes\b/.test(span.body) || /\b(bvhFetch|uBvh)\b/.test(span.body) || /\bstack\s*\[/.test(span.body));
        const loopIsSdf = !loopIsBvh && (
          (n >= 48 && (/\b(nearMap|landH|seaH|carSDF|thumbSDF|sdCone|mapAll|emberD)\b/.test(span.body)
            || /\bmap\s*\(/.test(span.body)
            || /\b(?:uEye|origin)\s*\+\s*rd\b/.test(span.body)))
          || (n >= 100 && /\b(uZero|uN0)\b/.test(span.body + ' ' + initStr))
        );
        const loopIsAo = !loopIsBvh && !loopIsSdf && n <= 32
          && ((isAo && !isRaymarch && !isConv) || /\b(occ|ssao|gtao|hbao|occlusion)\b/i.test(span.body));
        let cap;
        if (loopIsBvh) {
          cap = policy.bvhCap;
        } else if (loopIsSdf) {
          cap = policy.sdfRaymarchCap;
        } else if (loopIsAo) {
          cap = policy.aoCap;
        } else {
          cap = (n >= 28) ? policy.raymarchCap : policy.ssrCap;
        }
        return n > cap
          ? ('for (int ' + v + ' = ' + initStr + '; ' + v + ' ' + op + ' ' + cap + '; ' + inc + ')')
          : full;
      }
    );

    // Pass 3: symmetric 1D/2D convolution loops `-R..<=R` for large radii `R >= 12` (e.g. `-16..16`, `-24..24`).
    // Start at `-floor(R / s) * s` so center pixel `0` is ALWAYS visited symmetrically even when `convStride = 3`!
    if (policy.convStride > 1) {
      out = out.replace(
        /\bfor\s*\(\s*int\s+([A-Za-z_]\w*)\s*=\s*-\s*(\d+)\s*;\s*\1\s*<=\s*\2\s*;\s*(\+\+\s*\1|\1\s*\+\+|\1\s*\+=\s*1)\s*\)/g,
        function(full, v, rStr, _inc, offset) {
          const r = parseInt(rStr, 10);
          if (r < 12) return full;
          const span = extractLoopBodyAndTail(out, offset + full.length);
          if (/\b(u[A-Z_]\w*|\w*[Ll]ights?\w*|[A-Z][A-Z0-9_]{2,})\s*\[/.test(span.body)) return full;
          const s = policy.convStride;
          const start = Math.floor(r / s) * s;
          return 'for (int ' + v + ' = -' + start + '; ' + v + ' <= ' + start + '; ' + v + ' += ' + s + ')';
        }
      );
    }

    // Pass 4: expression bounds (`SAMPLES+24`, `2 * N + 40`) -> literal cap (valid in both GLSL ES 1.00 & 3.00).
    out = out.replace(
      /\bfor\s*\(\s*int\s+([A-Za-z_]\w*)\s*=\s*(0\s*\+\s*(?:uZero|uN0)|(?:uZero|uN0)\s*\+\s*0|uZero|uN0|0)\s*;\s*\1\s*(<|<=)\s*([A-Za-z_0-9*\s]+\+\s*(\d+))\s*;\s*(\+\+\s*\1|\1\s*\+\+|\1\s*\+=\s*1)\s*\)/g,
      function(full, v, initStr, op, _expr, addStr, inc, offset) {
        const k = parseInt(addStr, 10);
        if (k < 16) return full;
        const span = extractLoopBodyAndTail(out, offset + full.length);
        if (/\b(u[A-Z_]\w*|\w*[Ll]ights?\w*)\s*\[/.test(span.body)) return full;
        const cap = policy.raymarchCap;
        return 'for (int ' + v + ' = ' + initStr + '; ' + v + ' ' + op + ' ' + cap + '; ' + inc + ')';
      }
    );

    return out;
  }
"#;
