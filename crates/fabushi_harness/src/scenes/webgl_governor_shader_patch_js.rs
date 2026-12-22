//! WebGL2/WebGL1 shader & program prototype patching (`SP-F01` & `SP-F02`) extracted from
//! [`super::webgl_governor_patch_js`] to keep every source file strictly under the H1 800-line cap.
//!
//! Responsibilities:
//! - Async fragment loop governance (`shaderSource` -> `optimizeFragmentGlsl`, never wrapping `compileShader`)
//! - `KHR_parallel_shader_compile` (`0x91B1`) & `DELETE_STATUS` (`0x8B80`) uncached native forwarding
//! - Sync-stall suppression for non-rewritten `COMPILE_STATUS` / `LINK_STATUS` / `VALIDATE_STATUS`
//! - Rewritten-shader self-heal on compile/link failure — including after `deleteShader` was already
//!   called prior to `getProgramParameter(prog, LINK_STATUS)`.

pub(super) const WEBGL_GOVERNOR_SHADER_PATCH_JS: &str = r#"
  function patchWebGlShaderMethods(proto, orig) {
    const nCreateSh = orig.createShader, nShSrc = orig.shaderSource, nDelSh = orig.deleteShader;
    const nCompileSh = proto.compileShader, nGetShParam = orig.getShaderParameter, nGetShLog = orig.getShaderInfoLog;
    const nAttachSh = orig.attachShader, nDetachSh = orig.detachShader;
    const nLinkProg = orig.linkProgram, nGetProgParam = orig.getProgramParameter, nGetProgLog = orig.getProgramInfoLog, nDelProg = orig.deleteProgram;

    function isDynamicParam(pname) {
      return pname === GL_COMPLETION_STATUS_KHR || pname === GL_DELETE_STATUS;
    }

    function revertShaderToOriginal(gl, st, shader, program) {
      const meta = shader ? st.shaders.get(shader) : null;
      if (!meta || !meta.rewritten || typeof meta.originalSource !== 'string' || !nShSrc || !nCompileSh) {
        return false;
      }
      meta.rewritten = false;
      meta.failed = false;
      st.shaderParamCache.delete(shader);
      if (stats.shadersOptimized > 0) stats.shadersOptimized -= 1;
      if (meta.deleted) {
        if (!program || !nCreateSh || !nDetachSh || !nAttachSh) return false;
        try { nDetachSh.call(gl, program, shader); } catch (_) {}
        const attached = st.programShaders.get(program);
        if (attached) attached.delete(shader);
        const fresh = nCreateSh.call(gl, meta.type);
        if (!fresh) return false;
        st.shaders.set(fresh, {
          type: meta.type,
          originalSource: meta.originalSource,
          rewritten: false,
          deleted: true,
          failed: false
        });
        nShSrc.call(gl, fresh, meta.originalSource);
        nCompileSh.call(gl, fresh);
        nAttachSh.call(gl, program, fresh);
        if (attached) attached.add(fresh);
        if (nDelSh) { try { nDelSh.call(gl, fresh); } catch (_) {} }
        return true;
      }
      nShSrc.call(gl, shader, meta.originalSource);
      nCompileSh.call(gl, shader);
      return true;
    }

    if (nCreateSh) proto.createShader = function(type) {
      const sh = nCreateSh.call(this, type);
      if (sh) {
        getCtxState(this).shaders.set(sh, {
          type: type,
          originalSource: null,
          rewritten: false,
          deleted: false,
          failed: false
        });
      }
      return sh;
    };

    if (nShSrc) proto.shaderSource = function(shader, source) {
      const st = getCtxState(this);
      if (shader) st.shaderParamCache.delete(shader);
      const meta = shader ? st.shaders.get(shader) : null;
      if (meta) meta.failed = false;
      if (meta && meta.type === GL_FRAGMENT_SHADER && typeof source === 'string' && policy.shaderOpt) {
        meta.originalSource = source;
        const opt = optimizeFragmentGlsl(source);
        if (opt !== source) {
          meta.rewritten = true;
          stats.shadersOptimized += 1;
          return nShSrc.call(this, shader, opt);
        }
        meta.rewritten = false;
      }
      return nShSrc.call(this, shader, source);
    };

    if (nDelSh) proto.deleteShader = function(shader) {
      if (shader) {
        const st = getCtxState(this);
        const meta = st.shaders.get(shader);
        if (meta) meta.deleted = true;
        // Retain metadata in WeakMap `st.shaders` until GC so `attachShader -> linkProgram ->
        // deleteShader -> getProgramParameter(prog, LINK_STATUS)` can still detect and self-heal!
        st.shaderParamCache.delete(shader);
      }
      return nDelSh.call(this, shader);
    };

    if (nGetShParam) proto.getShaderParameter = function(shader, pname) {
      if (isDynamicParam(pname)) {
        return nGetShParam.call(this, shader, pname);
      }
      const st = getCtxState(this);
      let cache = shader ? st.shaderParamCache.get(shader) : null;
      if (cache && cache.has(pname)) return cache.get(pname);
      const meta = shader ? st.shaders.get(shader) : null;
      if (policy.active && pname === GL_COMPILE_STATUS && (!meta || !meta.rewritten)) {
        stats.syncStallsSuppressed += 1;
        if (shader) {
          if (!cache) { cache = new Map(); st.shaderParamCache.set(shader, cache); }
          cache.set(pname, true);
        }
        return true;
      }
      let res = nGetShParam.call(this, shader, pname);
      if (pname === GL_COMPILE_STATUS) {
        if (!res && revertShaderToOriginal(this, st, shader, null)) {
          res = nGetShParam.call(this, shader, pname);
        }
        if (meta) meta.failed = !res;
      }
      if (shader) {
        cache = st.shaderParamCache.get(shader);
        if (!cache) { cache = new Map(); st.shaderParamCache.set(shader, cache); }
        cache.set(pname, res);
      }
      return res;
    };

    if (nGetShLog) proto.getShaderInfoLog = function(shader) {
      if (policy.active && shader) {
        const st = this.__fabushiGlState || getCtxState(this);
        const meta = st.shaders.get(shader);
        if (!meta || (!meta.rewritten && !meta.failed)) {
          stats.syncStallsSuppressed += 1;
          return '';
        }
      }
      return nGetShLog.call(this, shader);
    };

    if (nAttachSh) proto.attachShader = function(program, shader) {
      if (program && shader) {
        const st = getCtxState(this);
        st.progParamCache.delete(program);
        st.progFailed.delete(program);
        let set = st.programShaders.get(program);
        if (!set) { set = new Set(); st.programShaders.set(program, set); }
        set.add(shader);
      }
      return nAttachSh.call(this, program, shader);
    };

    if (nDetachSh) proto.detachShader = function(program, shader) {
      if (program && shader) {
        const st = getCtxState(this);
        st.progParamCache.delete(program);
        st.progFailed.delete(program);
        const set = st.programShaders.get(program);
        if (set) set.delete(shader);
      }
      return nDetachSh.call(this, program, shader);
    };

    if (nLinkProg) proto.linkProgram = function(program) {
      if (program) {
        const st = getCtxState(this);
        st.progParamCache.delete(program);
        st.progFailed.delete(program);
      }
      return nLinkProg.call(this, program);
    };

    if (nDelProg) proto.deleteProgram = function(program) {
      if (program) {
        const st = getCtxState(this);
        st.programShaders.delete(program);
        st.progParamCache.delete(program);
        st.progFailed.delete(program);
      }
      return nDelProg.call(this, program);
    };

    if (nGetProgParam && nLinkProg) proto.getProgramParameter = function(program, pname) {
      if (isDynamicParam(pname)) {
        return nGetProgParam.call(this, program, pname);
      }
      const st = getCtxState(this);
      let cache = program ? st.progParamCache.get(program) : null;
      if (cache && cache.has(pname)) return cache.get(pname);
      if (policy.active && pname === GL_VALIDATE_STATUS) {
        stats.syncStallsSuppressed += 1;
        return true;
      }
      if (policy.active && pname === GL_LINK_STATUS && program) {
        const attached = st.programShaders.get(program);
        let hasRewritten = false;
        if (attached) {
          attached.forEach(function(sh) {
            const m = st.shaders.get(sh);
            if (m && m.rewritten) hasRewritten = true;
          });
        }
        if (!hasRewritten) {
          stats.syncStallsSuppressed += 1;
          if (!cache) { cache = new Map(); st.progParamCache.set(program, cache); }
          cache.set(pname, true);
          return true;
        }
      }
      let res = nGetProgParam.call(this, program, pname);
      if (pname === GL_LINK_STATUS && program) {
        if (!res) {
          const attached = st.programShaders.get(program);
          if (attached && attached.size > 0) {
            let reverted = false;
            const snapshot = Array.from(attached);
            for (let i = 0; i < snapshot.length; i++) {
              if (revertShaderToOriginal(this, st, snapshot[i], program)) reverted = true;
            }
            if (reverted) {
              st.progParamCache.delete(program);
              nLinkProg.call(this, program);
              res = nGetProgParam.call(this, program, pname);
            }
          }
        }
        if (res) st.progFailed.delete(program);
        else st.progFailed.set(program, true);
      }
      if (program) {
        cache = st.progParamCache.get(program);
        if (!cache) { cache = new Map(); st.progParamCache.set(program, cache); }
        cache.set(pname, res);
      }
      return res;
    };

    if (nGetProgLog) proto.getProgramInfoLog = function(program) {
      if (policy.active && program) {
        const st = this.__fabushiGlState || getCtxState(this);
        if (!st.progFailed.get(program)) {
          const attached = st.programShaders.get(program);
          let needsReal = false;
          if (attached) {
            attached.forEach(function(sh) {
              const m = st.shaders.get(sh);
              if (m && (m.rewritten || m.failed)) needsReal = true;
            });
          }
          if (!needsReal) {
            stats.syncStallsSuppressed += 1;
            return '';
          }
        }
      }
      return nGetProgLog.call(this, program);
    };
  }
"#;
