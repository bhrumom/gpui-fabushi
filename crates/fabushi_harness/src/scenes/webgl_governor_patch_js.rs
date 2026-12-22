//! WebGL2/WebGL1 prototype patching, coherent canvas/RT/viewport/uniform scaling, pre-draw
//! hysteresis adaptive DRS, zero-overhead `crisp` unpatch/passthrough, sync-stall suppression,
//! and shadow/cubemap cadence throttling (`SP-F01` & `SP-F02`) assembled into
//! [`super::webgl_governor_js`].

pub(super) const WEBGL_GOVERNOR_PATCH_JS: &str = r#"
  const patchedProtos = new Set();
  const webglCanvases = new Set();
  const webglContexts = new Set();
  const resUniformNameRe = /^(uRes|uResolution|iResolution|resolution|uScreenSize|uViewport|uSize|uRTSize|uInvRes|uTexel|uTexelSize|uPx|uInvResolution)$/i;
  const invUniformNameRe = /(inv|texel|px)/i;
  const scratchVec2 = typeof Float32Array === 'function' ? new Float32Array(2) : [0, 0];
  const scratchVec3 = typeof Float32Array === 'function' ? new Float32Array(3) : [0, 0, 0];

  function unpatchWebGlPrototype(proto) {
    if (!proto || !proto.__fabushiWebGlGovPatched || !proto.__fabushiOrigMethods) return;
    const orig = proto.__fabushiOrigMethods;
    const keys = Object.keys(orig);
    for (let i = 0; i < keys.length; i++) {
      const k = keys[i];
      try { proto[k] = orig[k]; } catch (_) {}
    }
    proto.__fabushiWebGlGovPatched = false;
  }

  function patchWebGlPrototype(proto) {
    if (!proto || proto.__fabushiWebGlGovPatched) return;
    proto.__fabushiWebGlGovPatched = true;
    patchedProtos.add(proto);

    const methodNames = [
      'activeTexture', 'bindTexture', 'deleteTexture',
      'bindRenderbuffer', 'deleteRenderbuffer',
      'bindFramebuffer', 'deleteFramebuffer',
      'texImage2D', 'texSubImage2D', 'texStorage2D', 'generateMipmap',
      'renderbufferStorage', 'renderbufferStorageMultisample',
      'framebufferTexture2D', 'framebufferRenderbuffer',
      'checkFramebufferStatus', 'readPixels', 'blitFramebuffer',
      'copyTexImage2D', 'copyTexSubImage2D', 'drawBuffers',
      'viewport', 'scissor',
      'clear', 'clearBufferfv', 'clearBufferiv', 'clearBufferuiv', 'clearBufferfi',
      'drawArrays', 'drawElements', 'drawRangeElements', 'drawArraysInstanced', 'drawElementsInstanced',
      'finish', 'flush',
      'createShader', 'shaderSource', 'deleteShader', 'getShaderParameter', 'getShaderInfoLog',
      'attachShader', 'detachShader', 'linkProgram', 'getProgramParameter', 'getProgramInfoLog', 'deleteProgram',
      'getUniformLocation', 'uniform2f', 'uniform2fv', 'uniform3f', 'uniform3fv'
    ];
    if (!proto.__fabushiOrigMethods) {
      const saved = Object.create(null);
      for (let i = 0; i < methodNames.length; i++) {
        const m = methodNames[i];
        if (typeof proto[m] === 'function') saved[m] = proto[m];
      }
      try { Object.defineProperty(proto, '__fabushiOrigMethods', { value: saved, configurable: true }); }
      catch (_) { proto.__fabushiOrigMethods = saved; }
    }
    const orig = proto.__fabushiOrigMethods;
    const nActiveTex = orig.activeTexture, nBindTex = orig.bindTexture, nDelTex = orig.deleteTexture;
    const nBindRb = orig.bindRenderbuffer, nDelRb = orig.deleteRenderbuffer;
    const nBindFbo = orig.bindFramebuffer, nDelFbo = orig.deleteFramebuffer;
    const nTexImg2D = orig.texImage2D, nTexSubImg2D = orig.texSubImage2D, nTexStor2D = orig.texStorage2D;
    const nGenMipmap = orig.generateMipmap;
    const nRbStor = orig.renderbufferStorage, nRbStorMs = orig.renderbufferStorageMultisample;
    const nFboTex2D = orig.framebufferTexture2D, nFboRb = orig.framebufferRenderbuffer;
    const nCheckFbo = orig.checkFramebufferStatus, nReadPixels = orig.readPixels, nBlitFbo = orig.blitFramebuffer;
    const nCopyTex2D = orig.copyTexImage2D, nCopyTexSub2D = orig.copyTexSubImage2D, nDrawBuffers = orig.drawBuffers;
    const nViewport = orig.viewport, nScissor = orig.scissor;
    const nClear = orig.clear, nClearFv = orig.clearBufferfv, nClearIv = orig.clearBufferiv;
    const nClearUiv = orig.clearBufferuiv, nClearFi = orig.clearBufferfi;
    const nDrawArrays = orig.drawArrays, nDrawElems = orig.drawElements, nDrawRange = orig.drawRangeElements;
    const nDrawArraysInst = orig.drawArraysInstanced, nDrawElemsInst = orig.drawElementsInstanced;
    const nFinish = orig.finish, nFlush = orig.flush;
    const nGetUniLoc = orig.getUniformLocation, nUni2f = orig.uniform2f, nUni2fv = orig.uniform2fv;
    const nUni3f = orig.uniform3f, nUni3fv = orig.uniform3fv;

    function syncActiveVpScissor(gl, st) {
      if (st.skippingPass) return;
      const dims = getActiveTargetDims(st, st.boundDrawFbo);
      if (nViewport && st.lastRequestedVp && (st.vpSkipped || st.vpRemapped || dims !== null)) {
        const req = st.lastRequestedVp;
        const m = dims ? remapRect(req[0], req[1], req[2], req[3], dims) : null;
        const tx = m ? m[0] : req[0], ty = m ? m[1] : req[1], tw = m ? m[2] : req[2], th = m ? m[3] : req[3];
        st.vpSkipped = false;
        st.vpRemapped = (tx !== req[0] || ty !== req[1] || tw !== req[2] || th !== req[3]);
        if (!st.realVp || st.realVp[0] !== tx || st.realVp[1] !== ty || st.realVp[2] !== tw || st.realVp[3] !== th) {
          st.realVp = writeRect4(st.realVp, tx, ty, tw, th);
          nViewport.call(gl, tx, ty, tw, th);
        }
      }
      if (nScissor && st.lastRequestedScissor && (st.scissorSkipped || st.scissorRemapped || dims !== null)) {
        const req = st.lastRequestedScissor;
        const m = dims ? remapRect(req[0], req[1], req[2], req[3], dims) : null;
        const tx = m ? m[0] : req[0], ty = m ? m[1] : req[1], tw = m ? m[2] : req[2], th = m ? m[3] : req[3];
        st.scissorSkipped = false;
        st.scissorRemapped = (tx !== req[0] || ty !== req[1] || tw !== req[2] || th !== req[3]);
        if (!st.realScissor || st.realScissor[0] !== tx || st.realScissor[1] !== ty || st.realScissor[2] !== tw || st.realScissor[3] !== th) {
          st.realScissor = writeRect4(st.realScissor, tx, ty, tw, th);
          nScissor.call(gl, tx, ty, tw, th);
        }
      }
    }
    function flushElidedBind(gl, st) {
      if (st.elidedDrawFbo !== null && nBindFbo) {
        const fbo = st.elidedDrawFbo, tgt = st.elidedTarget || GL_FRAMEBUFFER;
        st.elidedDrawFbo = null;
        st.skippingPass = false;
        nBindFbo.call(gl, tgt, fbo);
        if (tgt === GL_FRAMEBUFFER) { st.realBoundDrawFbo = fbo; st.realBoundReadFbo = fbo; }
        else if (tgt === GL_DRAW_FRAMEBUFFER) st.realBoundDrawFbo = fbo;
        else if (tgt === GL_READ_FRAMEBUFFER) st.realBoundReadFbo = fbo;
        syncActiveVpScissor(gl, st);
      }
    }
    function finishFboBuild(st) {
      if (!st.boundDrawFbo) return;
      const fm = st.fboMeta.get(st.boundDrawFbo);
      if (fm && fm.building) fm.building = false;
    }
    function isBuildingImmutableFbo(st, origW, origH) {
      if (!st.boundDrawFbo) return false;
      const fm = st.fboMeta.get(st.boundDrawFbo);
      if (!fm || (fm.colorAttachments.size === 0 && !fm.depthAttachment)) return true;
      if (!fm.building || fm.renderedCount > 0 || fm.origW !== origW || fm.origH !== origH || fm.colorAttachments.size === 0) return false;
      let allColorImmutable = true;
      fm.colorAttachments.forEach(function(att) { if (!att.meta || !att.meta.immutable) allColorImmutable = false; });
      return allColorImmutable;
    }
    function notePassRendered(gl, st) {
      noteGlDrawForGovernor(gl);
      if (!st.boundDrawFbo) return;
      const fm = st.fboMeta.get(st.boundDrawFbo);
      if (!fm) return;
      if (fm.building) fm.building = false;
      if ((fm.isShadowFbo || fm.isCubeFaceFbo) && fm.lastRenderedFrame !== frameSeq) {
        fm.lastRenderedFrame = frameSeq;
        fm.lastFlushEpoch = shadowFlushEpoch;
        fm.renderedCount += 1;
      }
    }
    function resizeMutableTex(gl, st, tex, meta, targetW, targetH) {
      if (!nTexImg2D || !nBindTex || !meta.mutable || meta.isCube || (meta.actualW === targetW && meta.actualH === targetH)) return;
      const prevTex = st.boundTex2D[st.activeUnit] || null;
      try {
        nBindTex.call(gl, GL_TEXTURE_2D, tex);
        nTexImg2D.call(gl, GL_TEXTURE_2D, 0, meta.internalFormat, targetW, targetH, meta.border || 0, meta.format, meta.type, null);
        meta.actualW = targetW; meta.actualH = targetH;
      } catch (_) {} finally { try { nBindTex.call(gl, GL_TEXTURE_2D, prevTex); } catch (_) {} }
    }
    function resizeRenderbuffer(gl, st, rb, meta, targetW, targetH) {
      if (!nBindRb || !nRbStor || (meta.actualW === targetW && meta.actualH === targetH)) return;
      const prevRb = st.boundRb || null;
      try {
        nBindRb.call(gl, GL_RENDERBUFFER, rb);
        if (meta.samples > 0 && nRbStorMs) nRbStorMs.call(gl, GL_RENDERBUFFER, meta.samples, meta.internalFormat, targetW, targetH);
        else nRbStor.call(gl, GL_RENDERBUFFER, meta.internalFormat, targetW, targetH);
        meta.actualW = targetW; meta.actualH = targetH;
      } catch (_) {} finally { try { nBindRb.call(gl, GL_RENDERBUFFER, prevRb); } catch (_) {} }
    }
    proto.__fabushiResizeMutableTex = resizeMutableTex;
    proto.__fabushiResizeRenderbuffer = resizeRenderbuffer;
    proto.__fabushiFlushElidedBind = flushElidedBind;
    proto.__fabushiNativeViewport = nViewport;
    proto.__fabushiNativeScissor = nScissor;

    function recomputeFbosForAttachment(st, obj) {
      if (!obj || st.trackedFbos.size === 0) return;
      st.trackedFbos.forEach(function(fbo) {
        const fm = st.fboMeta.get(fbo);
        if (!fm) return;
        let hit = !!(fm.depthAttachment && fm.depthAttachment.obj === obj);
        if (!hit) {
          fm.colorAttachments.forEach(function(att) {
            if (att.obj === obj) hit = true;
          });
        }
        if (hit) recomputeFboMeta(st, fm);
      });
    }

    function syncClampedShadowFbo(gl, st, fm) {
      const dm = fm.depthAttachment ? fm.depthAttachment.meta : null;
      let refMeta = null;
      fm.colorAttachments.forEach(function(att) {
        if (!refMeta && (att.isCube || (att.meta && att.meta.isCube)) && att.meta && att.meta.actualW > 0) {
          refMeta = att.meta;
        }
      });
      if (!refMeta && fm.depthAttachment && fm.depthAttachment.kind === 'tex' && !dm.mutable) refMeta = dm;
      if (!refMeta) {
        fm.colorAttachments.forEach(function(att) {
          if (!refMeta && att.kind === 'tex' && !att.meta.mutable) refMeta = att.meta;
        });
      }
      if (!refMeta && dm && dm.actualW > 0 && (dm.actualW !== dm.origW || dm.actualH !== dm.origH)) refMeta = dm;
      if (!refMeta) {
        fm.colorAttachments.forEach(function(att) {
          if (!refMeta && att.meta.actualW > 0 && (att.meta.actualW !== att.meta.origW || att.meta.actualH !== att.meta.origH)) {
            refMeta = att.meta;
          }
        });
      }
      if (!refMeta || refMeta.actualW <= 0) return;
      const ow = refMeta.origW, oh = refMeta.origH, tw = refMeta.actualW, th = refMeta.actualH;
      if (fm.depthAttachment && dm.origW === ow && dm.origH === oh && (dm.actualW !== tw || dm.actualH !== th)) {
        if (fm.depthAttachment.kind === 'tex') resizeMutableTex(gl, st, fm.depthAttachment.obj, dm, tw, th);
        else if (fm.depthAttachment.kind === 'rb') resizeRenderbuffer(gl, st, fm.depthAttachment.obj, dm, tw, th);
      }
      fm.colorAttachments.forEach(function(att) {
        if (att.isCube || (att.meta && att.meta.isCube)) return;
        if (att.meta.origW === ow && att.meta.origH === oh && (att.meta.actualW !== tw || att.meta.actualH !== th)) {
          if (att.kind === 'tex') resizeMutableTex(gl, st, att.obj, att.meta, tw, th);
          else if (att.kind === 'rb') resizeRenderbuffer(gl, st, att.obj, att.meta, tw, th);
        }
      });
    }

    if (nActiveTex) proto.activeTexture = function(u) { (this.__fabushiGlState || getCtxState(this)).activeUnit = Math.max(0, (u - GL_TEXTURE0) | 0); return nActiveTex.call(this, u); };
    if (nBindTex) proto.bindTexture = function(t, tex) {
      const st = this.__fabushiGlState || getCtxState(this);
      if (t === GL_TEXTURE_2D) st.boundTex2D[st.activeUnit] = tex || null;
      else if (t === GL_TEXTURE_CUBE_MAP) st.boundTexCube[st.activeUnit] = tex || null;
      return nBindTex.call(this, t, tex);
    };
    if (nDelTex) proto.deleteTexture = function(tex) {
      if (tex) {
        const st = this.__fabushiGlState || getCtxState(this);
        st.texMeta.delete(tex);
        st.screenPropTexs.delete(tex);
        if (st.hasCoalescedCanvas) st.canvasTexState.delete(tex);
      }
      return nDelTex.call(this, tex);
    };
    if (nBindRb) proto.bindRenderbuffer = function(t, rb) { if (t === GL_RENDERBUFFER) (this.__fabushiGlState || getCtxState(this)).boundRb = rb || null; return nBindRb.call(this, t, rb); };
    if (nDelRb) proto.deleteRenderbuffer = function(rb) {
      if (rb) {
        const st = this.__fabushiGlState || getCtxState(this);
        st.rbMeta.delete(rb);
        st.screenPropRbs.delete(rb);
      }
      return nDelRb.call(this, rb);
    };
    if (nBindFbo) proto.bindFramebuffer = function(t, fbo) {
      const st = this.__fabushiGlState || getCtxState(this), val = fbo || null;
      if (t === GL_READ_FRAMEBUFFER) {
        if (st.elidedDrawFbo !== null && st.elidedTarget === GL_FRAMEBUFFER) flushElidedBind(this, st);
        st.boundReadFbo = val;
        if (st.realBoundReadFbo === val) return;
        st.realBoundReadFbo = val;
        return nBindFbo.call(this, t, fbo);
      }
      const prevDrawFbo = st.boundDrawFbo;
      if (t === GL_FRAMEBUFFER || t === GL_DRAW_FRAMEBUFFER) {
        if (prevDrawFbo && prevDrawFbo !== val) finishFboBuild(st);
        st.boundDrawFbo = val;
        if (t === GL_FRAMEBUFFER) st.boundReadFbo = val;
      }
      if (policy.active && val !== null) {
        const fm = st.fboMeta.get(val);
        if (fm && shouldThrottleFboPass(fm)) {
          st.skippingPass = true;
          st.elidedDrawFbo = val;
          st.elidedTarget = t;
          stats.shadowPassesSkipped += 1;
          return;
        }
      }
      st.skippingPass = false;
      st.elidedDrawFbo = null;
      if (t === GL_DRAW_FRAMEBUFFER && st.realBoundReadFbo !== UNKNOWN_FBO && st.boundReadFbo !== st.realBoundReadFbo) {
        st.realBoundReadFbo = st.boundReadFbo;
        nBindFbo.call(this, GL_READ_FRAMEBUFFER, st.boundReadFbo);
      }
      if (t === GL_FRAMEBUFFER && st.realBoundDrawFbo === val && st.realBoundReadFbo === val) {
        syncActiveVpScissor(this, st);
        return;
      }
      if (t === GL_DRAW_FRAMEBUFFER && st.realBoundDrawFbo === val) {
        syncActiveVpScissor(this, st);
        return;
      }
      if (t === GL_FRAMEBUFFER) { st.realBoundDrawFbo = val; st.realBoundReadFbo = val; }
      else if (t === GL_DRAW_FRAMEBUFFER) st.realBoundDrawFbo = val;
      const r = nBindFbo.call(this, t, fbo);
      syncActiveVpScissor(this, st);
      return r;
    };
    if (nDelFbo) proto.deleteFramebuffer = function(fbo) {
      let deletedBoundDraw = false;
      const st = fbo ? (this.__fabushiGlState || getCtxState(this)) : null;
      if (fbo && st) {
        if (st.elidedDrawFbo === fbo) {
          flushElidedBind(this, st);
        }
        if (st.boundDrawFbo === fbo) { st.boundDrawFbo = null; deletedBoundDraw = true; }
        if (st.boundReadFbo === fbo) st.boundReadFbo = null;
        if (st.realBoundDrawFbo === fbo) st.realBoundDrawFbo = null;
        if (st.realBoundReadFbo === fbo) st.realBoundReadFbo = null;
        if (st.elidedDrawFbo === fbo) { st.elidedDrawFbo = null; st.skippingPass = false; }
        st.fboMeta.delete(fbo);
        st.trackedFbos.delete(fbo);
      }
      const res = nDelFbo.call(this, fbo);
      if (deletedBoundDraw && st) syncActiveVpScissor(this, st);
      return res;
    };

    if (nFinish && nFlush) {
      proto.finish = function() {
        if (policy.finishToFlush) { stats.finishesFlushed += 1; return nFlush.call(this); }
        return nFinish.call(this);
      };
    }

    if (nTexImg2D) {
      proto.texImage2D = function() {
        const argc = arguments.length;
        if (argc >= 6) {
          const target = arguments[0];
          const st = this.__fabushiGlState || getCtxState(this);
          const lvl = arguments[1] | 0;
          if (target === GL_TEXTURE_2D) {
            const tex = st.boundTex2D[st.activeUnit];
            if (lvl === 0 && (argc === 6 || (argc === 9 && arguments[8] != null))) {
              const src = argc === 6 ? arguments[5] : arguments[8];
              if (evaluateCanvasUploadCoalesce(st, tex, src)) return;
            }
            if (argc === 9 && arguments[8] == null) {
              if (tex && st.hasCoalescedCanvas) { const cs = st.canvasTexState.get(tex); if (cs) cs.skipMipmap = false; }
              let internalFmt = arguments[2], type = arguments[7];
              const origW = arguments[3] | 0, origH = arguments[4] | 0, border = arguments[5] | 0, fmt = arguments[6];
              const isDepth = isDepthFormat(internalFmt) || isDepthFormat(fmt);
              let floatDowngraded = false;
              if (lvl === 0) {
                if (policy.downgradeFloatRt && !isDepth && isDowngradableFloatColorRt(origW, origH)) {
                  const df = downgradeFloatFormat(internalFmt, type);
                  if (df.downgraded) {
                    internalFmt = df.internalFmt; type = df.type; floatDowngraded = true;
                    stats.floatRtsDowngraded += 1;
                  }
                }
                const plan = planRtSize(this, st, origW, origH, isDepth, true);
                if (plan.shadowClamped) stats.shadowMapsClamped += 1;
                if (plan.auxScaled) stats.auxFbosScaled += 1;
                if (tex) {
                  const prevMeta = st.texMeta.get(tex);
                  if (prevMeta) {
                    prevMeta.origW = origW; prevMeta.origH = origH;
                    prevMeta.actualW = plan.w; prevMeta.actualH = plan.h;
                    prevMeta.isDepth = isDepth; prevMeta.isCube = false;
                    prevMeta.shadowClamped = plan.shadowClamped; prevMeta.screenProp = plan.screenProp;
                    prevMeta.bootBaseW = plan.bootBaseW || 0; prevMeta.bootBaseH = plan.bootBaseH || 0;
                    prevMeta.mutable = true; prevMeta.immutable = false; prevMeta.floatDowngraded = floatDowngraded;
                    prevMeta.internalFormat = internalFmt; prevMeta.format = fmt; prevMeta.type = type; prevMeta.border = border;
                    recomputeFbosForAttachment(st, tex);
                  } else {
                    st.texMeta.set(tex, {
                      origW: origW, origH: origH, actualW: plan.w, actualH: plan.h,
                      isDepth: isDepth, isCube: false, shadowClamped: plan.shadowClamped, screenProp: plan.screenProp,
                      bootBaseW: plan.bootBaseW || 0, bootBaseH: plan.bootBaseH || 0,
                      mutable: true, immutable: false, floatDowngraded: floatDowngraded,
                      internalFormat: internalFmt, format: fmt, type: type, border: border
                    });
                  }
                  if (plan.screenProp > 0) st.screenPropTexs.add(tex);
                  else st.screenPropTexs.delete(tex);
                }
                const nextArgs = Array.prototype.slice.call(arguments);
                nextArgs[2] = internalFmt; nextArgs[3] = plan.w; nextArgs[4] = plan.h; nextArgs[7] = type;
                return nTexImg2D.apply(this, nextArgs);
              } else if (tex) {
                const baseMeta = st.texMeta.get(tex);
                if (baseMeta) {
                  let changed = false;
                  let effIfmt = internalFmt, effType = type, effW = origW, effH = origH;
                  if (baseMeta.floatDowngraded) {
                    const df = downgradeFloatFormat(effIfmt, effType);
                    if (df.downgraded) { effIfmt = df.internalFmt; effType = df.type; changed = true; }
                  }
                  if (baseMeta.actualW !== baseMeta.origW || baseMeta.actualH !== baseMeta.origH) {
                    effW = Math.max(1, baseMeta.actualW >> lvl);
                    effH = Math.max(1, baseMeta.actualH >> lvl);
                    changed = true;
                  }
                  if (changed) {
                    const nextArgs = Array.prototype.slice.call(arguments);
                    nextArgs[2] = effIfmt; nextArgs[3] = effW; nextArgs[4] = effH; nextArgs[7] = effType;
                    return nTexImg2D.apply(this, nextArgs);
                  }
                }
              }
            }
          } else if (isCubeFaceTarget(target) && argc === 9 && arguments[8] == null && policy.active) {
            let internalFmt = arguments[2], type = arguments[7];
            let w = arguments[3] | 0, h = arguments[4] | 0;
            const origW = w, origH = h;
            let floatDowngraded = false;
            if (policy.downgradeFloatRt && isDowngradableFloatColorRt(w, h)) {
              const df = downgradeFloatFormat(internalFmt, type);
              if (df.downgraded) { internalFmt = df.internalFmt; type = df.type; floatDowngraded = true; stats.floatRtsDowngraded += 1; }
            }
            const cubeTex = st.boundTexCube[st.activeUnit];
            if (lvl === 0) {
              if (w > policy.maxCubeRt || h > policy.maxCubeRt) {
                const s = policy.maxCubeRt / Math.max(w, h);
                w = Math.max(64, Math.round(w * s) & ~1);
                h = Math.max(64, Math.round(h * s) & ~1);
                stats.cubeRtsClamped += 1;
              }
              if (cubeTex) {
                const prevMeta = st.texMeta.get(cubeTex);
                if (prevMeta) {
                  prevMeta.origW = origW; prevMeta.origH = origH; prevMeta.actualW = w; prevMeta.actualH = h;
                  prevMeta.isDepth = false; prevMeta.isCube = true; prevMeta.shadowClamped = false;
                  prevMeta.screenProp = 0; prevMeta.bootBaseW = 0; prevMeta.bootBaseH = 0; prevMeta.mutable = true; prevMeta.immutable = false;
                  prevMeta.floatDowngraded = floatDowngraded;
                  prevMeta.internalFormat = internalFmt; prevMeta.format = arguments[6]; prevMeta.type = type; prevMeta.border = arguments[5] | 0;
                  recomputeFbosForAttachment(st, cubeTex);
                } else {
                  st.texMeta.set(cubeTex, {
                    origW: origW, origH: origH, actualW: w, actualH: h,
                    isDepth: false, isCube: true, shadowClamped: false, screenProp: 0,
                    mutable: true, immutable: false, floatDowngraded: floatDowngraded,
                    internalFormat: internalFmt, format: arguments[6], type: type, border: arguments[5] | 0
                  });
                }
              }
            } else if (cubeTex) {
              const baseMeta = st.texMeta.get(cubeTex);
              if (baseMeta && (baseMeta.actualW !== baseMeta.origW || baseMeta.actualH !== baseMeta.origH)) {
                w = Math.max(1, baseMeta.actualW >> lvl);
                h = Math.max(1, baseMeta.actualH >> lvl);
              }
            }
            const nextArgs = Array.prototype.slice.call(arguments);
            nextArgs[2] = internalFmt; nextArgs[3] = w; nextArgs[4] = h; nextArgs[7] = type;
            return nTexImg2D.apply(this, nextArgs);
          }
        }
        return nTexImg2D.apply(this, arguments);
      };
    }
    if (nTexSubImg2D) {
      proto.texSubImage2D = function() {
        const argc = arguments.length;
        if ((argc === 7 || argc === 9) && arguments[0] === GL_TEXTURE_2D && (arguments[1] | 0) === 0) {
          const st = this.__fabushiGlState || getCtxState(this);
          const tex = st.boundTex2D[st.activeUnit];
          const src = argc === 7 ? arguments[6] : arguments[8];
          if (evaluateCanvasUploadCoalesce(st, tex, src)) return;
        }
        return nTexSubImg2D.apply(this, arguments);
      };
    }
    if (nGenMipmap) {
      proto.generateMipmap = function(target) {
        if (policy.active && target === GL_TEXTURE_2D) {
          const st = this.__fabushiGlState || getCtxState(this);
          if (st.hasCoalescedCanvas) {
            const tex = st.boundTex2D[st.activeUnit];
            const cs = tex ? st.canvasTexState.get(tex) : null;
            if (cs && cs.skipMipmap) return;
          }
        }
        return nGenMipmap.call(this, target);
      };
    }
    if (nTexStor2D) {
      proto.texStorage2D = function(target, levels, internalFmt, width, height) {
        const st = this.__fabushiGlState || getCtxState(this), origW = width | 0, origH = height | 0;
        if (target === GL_TEXTURE_2D) {
          const isDepth = isDepthFormat(internalFmt);
          // NEVER shrink or float-downgrade Three.js Texture/DataTexture/CanvasTexture immutable storage
          // (even while rendering into a WebGLRenderTarget/EffectComposer FBO): only scale/downgrade
          // depth RTs or an FBO actively under immutable attachment construction!
          const buildingFbo = isBuildingImmutableFbo(st, origW, origH);
          let effFmt = internalFmt;
          if (buildingFbo && policy.downgradeFloatRt && !isDepth && isDowngradableFloatColorRt(origW, origH)) {
            const df = downgradeFloatFormat(effFmt, 0);
            if (df.downgraded) { effFmt = df.internalFmt; stats.floatRtsDowngraded += 1; }
          }
          let plan;
          let effLevels = levels;
          if (isDepth || buildingFbo) {
            plan = planRtSize(this, st, origW, origH, isDepth, buildingFbo);
            if (plan.shadowClamped) stats.shadowMapsClamped += 1;
            if (plan.auxScaled) stats.auxFbosScaled += 1;
            const maxLvls = Math.floor(Math.log2(Math.max(1, plan.w, plan.h))) + 1;
            effLevels = Math.max(1, Math.min(levels | 0, maxLvls));
          } else {
            plan = { w: origW, h: origH, shadowClamped: false, auxScaled: false, screenProp: 0 };
          }
          const tex = st.boundTex2D[st.activeUnit];
          if (tex) {
            st.texMeta.set(tex, {
              origW: origW, origH: origH, actualW: plan.w, actualH: plan.h,
              isDepth: isDepth, isCube: false, shadowClamped: plan.shadowClamped, screenProp: 0,
              mutable: false, immutable: true, internalFormat: effFmt, format: effFmt, type: 0, border: 0
            });
          }
          return nTexStor2D.call(this, target, effLevels, effFmt, plan.w, plan.h);
        }
        if (target === GL_TEXTURE_CUBE_MAP) {
          const isDepth = isDepthFormat(internalFmt);
          // NEVER shrink or float-downgrade Three.js CubeTexture immutable storage (even while rendering
          // into an offscreen WebGLRenderTarget): only clamp/downgrade depth or an FBO actively under
          // immutable RT construction!
          const buildingFbo = isBuildingImmutableFbo(st, origW, origH);
          let effFmt = internalFmt, w = origW, h = origH, effLevels = levels;
          if (buildingFbo && policy.active && policy.downgradeFloatRt && !isDepth && isDowngradableFloatColorRt(w, h)) {
            const df = downgradeFloatFormat(effFmt, 0);
            if (df.downgraded) { effFmt = df.internalFmt; stats.floatRtsDowngraded += 1; }
          }
          if (policy.active && (isDepth || buildingFbo) && (w > policy.maxCubeRt || h > policy.maxCubeRt)) {
            const s = policy.maxCubeRt / Math.max(w, h);
            w = Math.max(64, Math.round(w * s) & ~1);
            h = Math.max(64, Math.round(h * s) & ~1);
            stats.cubeRtsClamped += 1;
            const maxLvls = Math.floor(Math.log2(Math.max(1, w, h))) + 1;
            effLevels = Math.max(1, Math.min(levels | 0, maxLvls));
          }
          const cubeTex = st.boundTexCube[st.activeUnit];
          if (cubeTex) {
            st.texMeta.set(cubeTex, {
              origW: origW, origH: origH, actualW: w, actualH: h,
              isDepth: isDepth, isCube: true, shadowClamped: false, screenProp: 0,
              mutable: false, immutable: true, internalFormat: effFmt, format: effFmt, type: 0, border: 0
            });
          }
          return nTexStor2D.call(this, target, effLevels, effFmt, w, h);
        }
        return nTexStor2D.call(this, target, levels, internalFmt, width, height);
      };
    }
    function allocRb(gl, target, samples, internalFmt, width, height, multisample) {
      const st = gl.__fabushiGlState || getCtxState(gl), origW = width | 0, origH = height | 0, isDepth = isDepthFormat(internalFmt);
      let effFmt = internalFmt;
      if (policy.downgradeFloatRt && !isDepth && isDowngradableFloatColorRt(origW, origH)) {
        const df = downgradeFloatFormat(effFmt, 0);
        if (df.downgraded) { effFmt = df.internalFmt; stats.floatRtsDowngraded += 1; }
      }
      const plan = planRtSize(gl, st, origW, origH, isDepth, true);
      if (plan.shadowClamped) stats.shadowMapsClamped += 1;
      if (plan.auxScaled) stats.auxFbosScaled += 1;
      let effSamples = multisample ? (samples | 0) : 0;
      if (multisample && policy.active && effSamples > policy.maxMsaa) {
        effSamples = policy.maxMsaa;
        stats.msaaDowngraded += 1;
      }
      if (st.boundRb) {
        const prevRbMeta = st.rbMeta.get(st.boundRb);
        if (prevRbMeta) {
          prevRbMeta.origW = origW; prevRbMeta.origH = origH;
          prevRbMeta.actualW = plan.w; prevRbMeta.actualH = plan.h;
          prevRbMeta.isDepth = isDepth; prevRbMeta.shadowClamped = plan.shadowClamped;
          prevRbMeta.screenProp = plan.screenProp; prevRbMeta.bootBaseW = plan.bootBaseW || 0; prevRbMeta.bootBaseH = plan.bootBaseH || 0;
          prevRbMeta.internalFormat = effFmt; prevRbMeta.format = effFmt; prevRbMeta.samples = effSamples;
          recomputeFbosForAttachment(st, st.boundRb);
        } else {
          st.rbMeta.set(st.boundRb, {
            origW: origW, origH: origH, actualW: plan.w, actualH: plan.h,
            isDepth: isDepth, shadowClamped: plan.shadowClamped, screenProp: plan.screenProp,
            bootBaseW: plan.bootBaseW || 0, bootBaseH: plan.bootBaseH || 0,
            internalFormat: effFmt, format: effFmt, samples: effSamples
          });
        }
        if (plan.screenProp > 0) st.screenPropRbs.add(st.boundRb);
        else st.screenPropRbs.delete(st.boundRb);
      }
      if (!multisample || (effSamples === 0 && nRbStor)) return nRbStor.call(gl, target, effFmt, plan.w, plan.h);
      return nRbStorMs.call(gl, target, effSamples, effFmt, plan.w, plan.h);
    }
    if (nRbStor) proto.renderbufferStorage = function(t, fmt, w, h) { return allocRb(this, t, 0, fmt, w, h, false); };
    if (nRbStorMs) proto.renderbufferStorageMultisample = function(t, s, fmt, w, h) { return allocRb(this, t, s, fmt, w, h, true); };

    function attachToFbo(gl, target, attachment, kind, obj, textarget) {
      const st = gl.__fabushiGlState || getCtxState(gl), fbo = (target === GL_READ_FRAMEBUFFER) ? st.boundReadFbo : st.boundDrawFbo;
      if (!fbo) return;
      const fm = getOrCreateFboMeta(st, fbo);
      const meta = obj ? (kind === 'tex' ? st.texMeta.get(obj) : st.rbMeta.get(obj)) : null;
      const isCube = kind === 'tex' && isCubeFaceTarget(textarget);
      if (isColorAttachment(attachment)) {
        if (meta) fm.colorAttachments.set(attachment, { kind: kind, obj: obj, meta: meta, isCube: isCube });
        else if (isCube && obj) fm.colorAttachments.set(attachment, { kind: kind, obj: obj, meta: { origW: 0, origH: 0, actualW: 0, actualH: 0, internalFormat: 0 }, isCube: true });
        else fm.colorAttachments.delete(attachment);
      } else if (isDepthAttachment(attachment)) {
        fm.depthAttachment = meta ? { kind: kind, obj: obj, meta: meta } : null;
      }
      syncClampedShadowFbo(gl, st, fm);
      recomputeFboMeta(st, fm);
    }
    if (nFboTex2D) proto.framebufferTexture2D = function(t, a, tt, tex, lvl) {
      const st = this.__fabushiGlState || getCtxState(this);
      flushElidedBind(this, st);
      const r = nFboTex2D.call(this, t, a, tt, tex, lvl);
      attachToFbo(this, t, a, 'tex', tex, tt);
      return r;
    };
    if (nFboRb) proto.framebufferRenderbuffer = function(t, a, rbt, rb) {
      const st = this.__fabushiGlState || getCtxState(this);
      flushElidedBind(this, st);
      const r = nFboRb.call(this, t, a, rbt, rb);
      attachToFbo(this, t, a, 'rb', rb, 0);
      return r;
    };
    if (nCheckFbo) proto.checkFramebufferStatus = function(t) { const st = this.__fabushiGlState || getCtxState(this); flushElidedBind(this, st); finishFboBuild(st); return nCheckFbo.call(this, t); };
    if (nReadPixels) proto.readPixels = function(x, y, w, h, fmt, type, dst) {
      const st = this.__fabushiGlState || getCtxState(this);
      flushElidedBind(this, st);
      finishFboBuild(st);
      const dims = policy.active ? getActiveTargetDims(st, st.boundReadFbo) : null;
      const rw = w | 0, rh = h | 0;
      if (dims && ArrayBuffer.isView(dst) && dst.BYTES_PER_ELEMENT > 0 && dst.BYTES_PER_ELEMENT <= 4 && rw > 0 && rh > 0) {
        const r = remapRect(x | 0, y | 0, rw, rh, dims);
        if (r) {
          const sx = Math.max(0, Math.min(dims.actualW - 1, r[0]));
          const sy = Math.max(0, Math.min(dims.actualH - 1, r[1]));
          const sw = Math.max(1, Math.min(dims.actualW - sx, r[2]));
          const sh = Math.max(1, Math.min(dims.actualH - sy, r[3]));
          if (sw === rw && sh === rh) {
            return arguments.length >= 8
              ? nReadPixels.call(this, sx, sy, rw, rh, fmt, type, dst, arguments[7])
              : nReadPixels.call(this, sx, sy, rw, rh, fmt, type, dst);
          }
          const packed = type === 0x8363 || type === 0x8033 || type === 0x8034 || type === 0x8368 || type === 0x8C3B || type === 0x8C3E || type === 0x84FA;
          const ch = packed ? 1 : ((fmt === 0x1908 || fmt === 0x8D99) ? 4 : ((fmt === 0x1907 || fmt === 0x8D98) ? 3 : ((fmt === 0x8227 || fmt === 0x8228 || fmt === 0x190A) ? 2 : 1)));
          const bpe = dst.BYTES_PER_ELEMENT, dstOff = arguments.length >= 8 ? (arguments[7] | 0) : 0;
          let align = 4;
          if (typeof this.getParameter === 'function') { const p = this.getParameter(0x0D05); if (p === 1 || p === 2 || p === 4 || p === 8) align = p; }
          const a = align > bpe ? align : bpe;
          let tmpStride = ((sw * ch * bpe + a - 1) & ~(a - 1)) / bpe;
          let dstStride = ((rw * ch * bpe + a - 1) & ~(a - 1)) / bpe;
          if (dstOff < 0 || dstOff + (rh - 1) * dstStride + rw * ch > dst.length) {
            if (dstOff >= 0 && dstOff + rw * rh * ch <= dst.length) { tmpStride = sw * ch; dstStride = rw * ch; }
            else return nReadPixels.apply(this, arguments);
          }
          const tmp = new dst.constructor(tmpStride * sh);
          nReadPixels.call(this, sx, sy, sw, sh, fmt, type, tmp);
          const isIntFmt = fmt === 0x8D99 || fmt === 0x8D98 || fmt === 0x8228 || fmt === 0x8D94;
          resampleReadPixels(tmp, dst, dstOff, sw, sh, rw, rh, ch, tmpStride, dstStride, type === 0x1406 && !isIntFmt && bpe === 4, type === 0x1401 && !isIntFmt && bpe === 1);
          return;
        }
      }
      return nReadPixels.apply(this, arguments);
    };
    if (nCopyTex2D) proto.copyTexImage2D = function() { flushElidedBind(this, this.__fabushiGlState || getCtxState(this)); return nCopyTex2D.apply(this, arguments); };
    if (nCopyTexSub2D) proto.copyTexSubImage2D = function() { flushElidedBind(this, this.__fabushiGlState || getCtxState(this)); return nCopyTexSub2D.apply(this, arguments); };
    if (nDrawBuffers) proto.drawBuffers = function(b) { const st = this.__fabushiGlState || getCtxState(this); flushElidedBind(this, st); finishFboBuild(st); return nDrawBuffers.call(this, b); };
    if (nBlitFbo) proto.blitFramebuffer = function(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter) {
      const st = this.__fabushiGlState || getCtxState(this);
      flushElidedBind(this, st);
      finishFboBuild(st);
      const rDims = getActiveTargetDims(st, st.boundReadFbo);
      const dDims = getActiveTargetDims(st, st.boundDrawFbo);
      if (!rDims && !dDims) return nBlitFbo.call(this, sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter);
      const sr = rDims ? remapBlitCoords(sx0, sy0, sx1, sy1, rDims) : null;
      const dr = dDims ? remapBlitCoords(dx0, dy0, dx1, dy1, dDims) : null;
      return nBlitFbo.call(
        this,
        sr ? sr[0] : sx0, sr ? sr[1] : sy0, sr ? sr[2] : sx1, sr ? sr[3] : sy1,
        dr ? dr[0] : dx0, dr ? dr[1] : dy0, dr ? dr[2] : dx1, dr ? dr[3] : dy1,
        mask, filter
      );
    };

    if (nViewport) proto.viewport = function(x, y, w, h) {
      const st = this.__fabushiGlState || getCtxState(this);
      st.lastRequestedVp = writeRect4(st.lastRequestedVp, x, y, w, h);
      if (st.skippingPass) { st.vpSkipped = true; return; }
      st.vpSkipped = false;
      if (!st.boundDrawFbo) st.lastDefaultVp = normalizeDefaultRect(x, y, w, h, st.defaultFbo);
      const dims = getActiveTargetDims(st, st.boundDrawFbo);
      const m = dims ? remapRect(x, y, w, h, dims) : null;
      const tx = m ? m[0] : x, ty = m ? m[1] : y, tw = m ? m[2] : w, th = m ? m[3] : h;
      st.vpRemapped = (tx !== x || ty !== y || tw !== w || th !== h);
      st.realVp = writeRect4(st.realVp, tx, ty, tw, th);
      return nViewport.call(this, tx, ty, tw, th);
    };
    if (nScissor) proto.scissor = function(x, y, w, h) {
      const st = this.__fabushiGlState || getCtxState(this);
      st.lastRequestedScissor = writeRect4(st.lastRequestedScissor, x, y, w, h);
      if (st.skippingPass) { st.scissorSkipped = true; return; }
      st.scissorSkipped = false;
      if (!st.boundDrawFbo) st.lastDefaultScissor = normalizeDefaultRect(x, y, w, h, st.defaultFbo);
      const dims = getActiveTargetDims(st, st.boundDrawFbo);
      const m = dims ? remapRect(x, y, w, h, dims) : null;
      const tx = m ? m[0] : x, ty = m ? m[1] : y, tw = m ? m[2] : w, th = m ? m[3] : h;
      st.scissorRemapped = (tx !== x || ty !== y || tw !== w || th !== h);
      st.realScissor = writeRect4(st.realScissor, tx, ty, tw, th);
      return nScissor.call(this, tx, ty, tw, th);
    };

    if (nClear) proto.clear = function(m) {
      const st = this.__fabushiGlState || getCtxState(this);
      if (st.skippingPass) return;
      finishFboBuild(st);
      return nClear.call(this, m);
    };
    if (nClearFv) proto.clearBufferfv = function() { const st = this.__fabushiGlState || getCtxState(this); if (st.skippingPass) return; finishFboBuild(st); return nClearFv.apply(this, arguments); };
    if (nClearIv) proto.clearBufferiv = function() { const st = this.__fabushiGlState || getCtxState(this); if (st.skippingPass) return; finishFboBuild(st); return nClearIv.apply(this, arguments); };
    if (nClearUiv) proto.clearBufferuiv = function() { const st = this.__fabushiGlState || getCtxState(this); if (st.skippingPass) return; finishFboBuild(st); return nClearUiv.apply(this, arguments); };
    if (nClearFi) proto.clearBufferfi = function() { const st = this.__fabushiGlState || getCtxState(this); if (st.skippingPass) return; finishFboBuild(st); return nClearFi.apply(this, arguments); };
    if (nDrawArrays) proto.drawArrays = function(m, f, c) {
      const st = this.__fabushiGlState || getCtxState(this);
      if (st.skippingPass) return;
      notePassRendered(this, st);
      return nDrawArrays.call(this, m, f, c);
    };
    if (nDrawElems) proto.drawElements = function(m, c, t, o) {
      const st = this.__fabushiGlState || getCtxState(this);
      if (st.skippingPass) return;
      notePassRendered(this, st);
      return nDrawElems.call(this, m, c, t, o);
    };
    if (nDrawRange) proto.drawRangeElements = function(m, s, e, c, t, o) {
      const st = this.__fabushiGlState || getCtxState(this);
      if (st.skippingPass) return;
      notePassRendered(this, st);
      return nDrawRange.call(this, m, s, e, c, t, o);
    };
    if (nDrawArraysInst) proto.drawArraysInstanced = function(m, f, c, ic) {
      const st = this.__fabushiGlState || getCtxState(this);
      if (st.skippingPass) return;
      notePassRendered(this, st);
      return nDrawArraysInst.call(this, m, f, c, ic);
    };
    if (nDrawElemsInst) proto.drawElementsInstanced = function(m, c, t, o, ic) {
      const st = this.__fabushiGlState || getCtxState(this);
      if (st.skippingPass) return;
      notePassRendered(this, st);
      return nDrawElemsInst.call(this, m, c, t, o, ic);
    };

    if (nGetUniLoc) proto.getUniformLocation = function(prog, name) {
      const loc = nGetUniLoc.call(this, prog, name);
      if (loc && typeof name === 'string' && resUniformNameRe.test(name)) {
        (this.__fabushiGlState || getCtxState(this)).resUniformLocs.set(loc, { isInv: invUniformNameRe.test(name) });
      }
      return loc;
    };
    if (nUni2f) proto.uniform2f = function(loc, x, y) {
      const st = this.__fabushiGlState;
      if (st && loc) {
        const tag = st.resUniformLocs.get(loc);
        if (tag) {
          const dims = getUniformTargetDims(st);
          const r = dims ? remapResPair(dims, tag, x, y) : null;
          if (r) return nUni2f.call(this, loc, r[0], r[1]);
        }
      }
      return nUni2f.call(this, loc, x, y);
    };
    if (nUni2fv) proto.uniform2fv = function(loc, v) {
      const st = this.__fabushiGlState;
      if (arguments.length === 2 && st && loc && v && v.length === 2) {
        const tag = st.resUniformLocs.get(loc);
        if (tag) {
          const dims = getUniformTargetDims(st);
          const r = dims ? remapResPair(dims, tag, v[0], v[1]) : null;
          if (r) { scratchVec2[0] = r[0]; scratchVec2[1] = r[1]; return nUni2fv.call(this, loc, scratchVec2); }
        }
      }
      return nUni2fv.apply(this, arguments);
    };
    if (nUni3f) proto.uniform3f = function(loc, x, y, z) {
      const st = this.__fabushiGlState;
      if (st && loc) {
        const tag = st.resUniformLocs.get(loc);
        if (tag && !tag.isInv) {
          const dims = getUniformTargetDims(st);
          const r = dims ? remapResPair(dims, tag, x, y) : null;
          if (r) return nUni3f.call(this, loc, r[0], r[1], z);
        }
      }
      return nUni3f.call(this, loc, x, y, z);
    };
    if (nUni3fv) proto.uniform3fv = function(loc, v) {
      const st = this.__fabushiGlState;
      if (arguments.length === 2 && st && loc && v && v.length === 3) {
        const tag = st.resUniformLocs.get(loc);
        if (tag && !tag.isInv) {
          const dims = getUniformTargetDims(st);
          const r = dims ? remapResPair(dims, tag, v[0], v[1]) : null;
          if (r) { scratchVec3[0] = r[0]; scratchVec3[1] = r[1]; scratchVec3[2] = v[2]; return nUni3fv.call(this, loc, scratchVec3); }
        }
      }
      return nUni3fv.apply(this, arguments);
    };

    patchWebGlShaderMethods(proto, orig);
  }
"#;
