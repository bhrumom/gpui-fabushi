//! V8 early-injection stealth bootstrap template parameterized by `fingerprint_runtime`.
//!
//! Security & anti-detect invariants:
//! - Strict mode (`'use strict'`), zero hardcoded brand names in runtime identifiers.
//! - Idempotent per window via a per-profile non-enumerable `Symbol.for(cfg.guardSym)`.
//! - `Function.prototype.toString` masking via `WeakMap` so all patched getters/methods return
//!   native-shaped strings (`function <name>() { [native code] }`).
//! - Prototype-level getters (`Navigator.prototype`, `Screen.prototype`) so `Object.getOwnPropertyNames(navigator)`
//!   stays clean.
//! - Non-destructive canvas read noise via detached scratch canvas; WeakSet audio dedup;
//!   identity-preserving `DOMRect` sub-pixel offsets; same-origin iframe propagation.

pub(crate) const STEALTH_BOOTSTRAP_TEMPLATE: &str = r#"(function(cfg){
'use strict';
function mix32(seed,x){
  let h=(seed^x)>>>0;
  h=Math.imul(h^(h>>>16),0x85ebca6b)>>>0;
  h=Math.imul(h^(h>>>13),0xc2b2ae35)>>>0;
  return (h^(h>>>16))>>>0;
}
function strHash32(seed,s){
  let h=seed>>>0;
  for(let i=0;i<s.length;i++){h=mix32(h,(s.charCodeAt(i)+i*31)>>>0);}
  return h>>>0;
}
function signedDelta(seed,x,amp){
  return (((mix32(seed,x)/4294967295)*2)-1)*amp;
}
function perturbPixels(data,seed){
  const pxCount=(data.length>>>2);
  if(pxCount===0)return;
  for(let p=0;p<pxCount;p++){
    const o=p<<2;
    if(data[o+3]===0)continue;
    if((mix32(seed,p)&7)!==0)continue;
    const ch=mix32(seed^0x27d4eb2d,p)%3;
    const d=(mix32(seed^0x9e3779b9,p)&1)?1:-1;
    const v=data[o+ch]+d;
    data[o+ch]=v<0?0:(v>255?255:v);
  }
}
function findDesc(obj,prop){
  let cur=obj;
  while(cur){
    try{
      const d=Object.getOwnPropertyDescriptor(cur,prop);
      if(d)return d;
      cur=Object.getPrototypeOf(cur);
    }catch(_){return null;}
  }
  return null;
}
const nativeMap=new WeakMap();
const patchedFnProtos=new WeakSet();
function markNative(fn,name){
  if(typeof fn!=='function')return fn;
  const label=typeof name==='string'?name:(fn.name||'');
  nativeMap.set(fn,'function '+label+'() { [native code] }');
  try{Object.defineProperty(fn,'name',{value:label,configurable:true});}catch(_){}
  return fn;
}
function applyToWindow(win){
  if(!win||typeof win!=='object')return;
  let guardSym;
  try{
    guardSym=Symbol.for(cfg.guardSym);
    if(win[guardSym])return;
    Object.defineProperty(win,guardSym,{value:1,enumerable:false,configurable:false,writable:false});
  }catch(_){return;}

  const FnProto=win.Function&&win.Function.prototype;
  const origToString=FnProto&&FnProto.toString;
  if(FnProto&&typeof origToString==='function'&&!patchedFnProtos.has(FnProto)){
    patchedFnProtos.add(FnProto);
    const patchedToString=function toString(){
      if(nativeMap.has(this))return nativeMap.get(this);
      return origToString.call(this);
    };
    markNative(patchedToString,'toString');
    try{
      Object.defineProperty(FnProto,'toString',{
        value:patchedToString,writable:true,enumerable:false,configurable:true
      });
    }catch(_){}
  }

  function defineGetter(target,prop,fn){
    if(!target)return;
    try{
      const getter=function(){return fn.call(this);};
      markNative(getter,'get '+prop);
      Object.defineProperty(target,prop,{
        get:getter,set:undefined,enumerable:true,configurable:true
      });
    }catch(_){}
  }
  function wrapMethod(proto,prop,factory){
    if(!proto)return;
    let orig;
    try{orig=proto[prop];}catch(_){return;}
    if(typeof orig!=='function')return;
    try{
      const wrapped=factory(orig);
      markNative(wrapped,prop);
      Object.defineProperty(proto,prop,{
        value:wrapped,writable:true,enumerable:true,configurable:true
      });
    }catch(_){}
  }

  // 1. Navigator & Client Hints
  const navProto=(win.Navigator&&win.Navigator.prototype)||win.navigator;
  if(navProto){
    const frozenLangs=Object.freeze(cfg.languages.slice());
    defineGetter(navProto,'webdriver',function(){return false;});
    defineGetter(navProto,'platform',function(){return cfg.platform;});
    defineGetter(navProto,'hardwareConcurrency',function(){return cfg.hw;});
    defineGetter(navProto,'deviceMemory',function(){return cfg.mem;});
    defineGetter(navProto,'maxTouchPoints',function(){return cfg.touch;});
    defineGetter(navProto,'language',function(){return cfg.locale;});
    defineGetter(navProto,'languages',function(){return frozenLangs;});
    defineGetter(navProto,'vendor',function(){return cfg.vendor;});

    const existingUad=win.navigator&&win.navigator.userAgentData;
    const needsUad=!existingUad||existingUad.platform!==cfg.ch.platform||existingUad.mobile!==cfg.ch.mobile||!Array.isArray(existingUad.brands)||existingUad.brands.length===0;
    if(needsUad){
      const brandsFrozen=Object.freeze(cfg.ch.brands.map(function(b){return Object.freeze({brand:b.brand,version:b.version});}));
      const fullFrozen=Object.freeze(cfg.ch.fullVersionList.map(function(b){return Object.freeze({brand:b.brand,version:b.version});}));
      const formFrozen=Object.freeze(cfg.ch.formFactors.slice());
      const getHighEntropyValues=markNative(function getHighEntropyValues(hints){
        const out={brands:brandsFrozen.slice(),mobile:cfg.ch.mobile,platform:cfg.ch.platform};
        const req=Array.isArray(hints)?hints:[];
        const map={
          architecture:cfg.ch.architecture,
          bitness:cfg.ch.bitness,
          formFactors:formFrozen.slice(),
          fullVersionList:fullFrozen.slice(),
          model:cfg.ch.model,
          platformVersion:cfg.ch.platformVersion,
          uaFullVersion:cfg.uaFullVersion,
          wow64:cfg.ch.wow64
        };
        for(let i=0;i<req.length;i++){
          const k=String(req[i]);
          if(Object.prototype.hasOwnProperty.call(map,k))out[k]=map[k];
        }
        return Promise.resolve(out);
      },'getHighEntropyValues');
      const toJSON=markNative(function toJSON(){
        return {brands:brandsFrozen.slice(),mobile:cfg.ch.mobile,platform:cfg.ch.platform};
      },'toJSON');
      const uad=Object.create(win.NavigatorUAData?win.NavigatorUAData.prototype:Object.prototype);
      Object.defineProperties(uad,{
        brands:{get:markNative(function(){return brandsFrozen;},'get brands'),enumerable:true,configurable:true},
        mobile:{get:markNative(function(){return cfg.ch.mobile;},'get mobile'),enumerable:true,configurable:true},
        platform:{get:markNative(function(){return cfg.ch.platform;},'get platform'),enumerable:true,configurable:true},
        getHighEntropyValues:{value:getHighEntropyValues,enumerable:true,configurable:true,writable:true},
        toJSON:{value:toJSON,enumerable:true,configurable:true,writable:true}
      });
      defineGetter(navProto,'userAgentData',function(){return uad;});
    }
  }

  // 2. Screen & Window OSR Geometry Realism
  const scrProto=(win.Screen&&win.Screen.prototype)||win.screen;
  if(scrProto){
    defineGetter(scrProto,'width',function(){return cfg.scr.w;});
    defineGetter(scrProto,'height',function(){return cfg.scr.h;});
    defineGetter(scrProto,'availWidth',function(){return cfg.scr.aw;});
    defineGetter(scrProto,'availHeight',function(){return cfg.scr.ah;});
    defineGetter(scrProto,'availLeft',function(){return cfg.scr.ax;});
    defineGetter(scrProto,'availTop',function(){return cfg.scr.ay;});
    defineGetter(scrProto,'colorDepth',function(){return cfg.scr.cd;});
    defineGetter(scrProto,'pixelDepth',function(){return cfg.scr.cd;});
  }
  const descIW=findDesc(win,'innerWidth');
  const descIH=findDesc(win,'innerHeight');
  const descOW=findDesc(win,'outerWidth');
  const descOH=findDesc(win,'outerHeight');
  const readNum=function(desc,fallback){
    try{
      const v=desc&&desc.get?desc.get.call(win):(desc&&'value' in desc?desc.value:fallback);
      return (typeof v==='number'&&v>0)?v:fallback;
    }catch(_){return fallback;}
  };
  defineGetter(win,'devicePixelRatio',function(){return cfg.scr.dpr;});
  defineGetter(win,'screenX',function(){return cfg.scr.wx;});
  defineGetter(win,'screenLeft',function(){return cfg.scr.wx;});
  defineGetter(win,'screenY',function(){return cfg.scr.wy;});
  defineGetter(win,'screenTop',function(){return cfg.scr.wy;});
  defineGetter(win,'outerWidth',function(){
    const iw=readNum(descIW,cfg.scr.vw);
    const ow=readNum(descOW,0);
    if(cfg.scr.csi>0&&ow<iw+cfg.scr.csi)return iw+cfg.scr.csi;
    return ow||(iw+cfg.scr.csi);
  });
  defineGetter(win,'outerHeight',function(){
    const ih=readNum(descIH,cfg.scr.vh);
    const oh=readNum(descOH,0);
    if(cfg.scr.cti>0&&oh<ih+cfg.scr.cti)return ih+cfg.scr.cti;
    return oh||(ih+cfg.scr.cti);
  });

  // 3. Canvas 2D Deterministic Noise (non-destructive via detached clone)
  if(cfg.canvasNoise){
    const ctx2dProto=win.CanvasRenderingContext2D&&win.CanvasRenderingContext2D.prototype;
    const origGetImageData=ctx2dProto&&ctx2dProto.getImageData;
    if(typeof origGetImageData==='function'){
      wrapMethod(ctx2dProto,'getImageData',function(orig){
        return function getImageData(){
          const img=orig.apply(this,arguments);
          if(img&&img.data)perturbPixels(img.data,cfg.seeds.canvas);
          return img;
        };
      });
    }
    const clonePerturbed=function(canvas){
      if(!canvas||!canvas.width||!canvas.height||!win.document||typeof win.document.createElement!=='function')return null;
      if(typeof origGetImageData!=='function')return null;
      try{
        const clone=win.document.createElement('canvas');
        clone.width=canvas.width;
        clone.height=canvas.height;
        const c2d=clone.getContext('2d');
        if(!c2d)return null;
        c2d.drawImage(canvas,0,0);
        const img=origGetImageData.call(c2d,0,0,clone.width,clone.height);
        if(img&&img.data){
          perturbPixels(img.data,cfg.seeds.canvas);
          c2d.putImageData(img,0,0);
        }
        return clone;
      }catch(_){return null;}
    };
    const canvasProto=win.HTMLCanvasElement&&win.HTMLCanvasElement.prototype;
    wrapMethod(canvasProto,'toDataURL',function(orig){
      return function toDataURL(){
        const clone=clonePerturbed(this);
        return orig.apply(clone||this,arguments);
      };
    });
    wrapMethod(canvasProto,'toBlob',function(orig){
      return function toBlob(){
        const clone=clonePerturbed(this);
        return orig.apply(clone||this,arguments);
      };
    });
    const offProto=win.OffscreenCanvas&&win.OffscreenCanvas.prototype;
    wrapMethod(offProto,'convertToBlob',function(orig){
      return function convertToBlob(){
        try{
          if(typeof win.OffscreenCanvas==='function'&&this.width>0&&this.height>0){
            const c=new win.OffscreenCanvas(this.width,this.height);
            const ctx=c.getContext('2d');
            if(ctx&&typeof ctx.drawImage==='function'&&typeof ctx.getImageData==='function'){
              ctx.drawImage(this,0,0);
              const img=ctx.getImageData(0,0,c.width,c.height);
              if(img&&img.data){
                perturbPixels(img.data,cfg.seeds.canvas);
                ctx.putImageData(img,0,0);
                return orig.apply(c,arguments);
              }
            }
          }
        }catch(_){}
        return orig.apply(this,arguments);
      };
    });
  }

  // 4. WebGL / WebGL2 Realism & Optional Readback Noise
  const patchWebGl=function(proto){
    if(!proto)return;
    wrapMethod(proto,'getParameter',function(orig){
      return function getParameter(p){
        if(p===37445)return cfg.gl.uv;
        if(p===37446)return cfg.gl.ur;
        if(p===7936)return cfg.gl.v;
        if(p===7937)return cfg.gl.r;
        if(p===3379)return cfg.gl.mts;
        return orig.apply(this,arguments);
      };
    });
    if(cfg.gl.noise){
      wrapMethod(proto,'readPixels',function(orig){
        return function readPixels(){
          const res=orig.apply(this,arguments);
          const pixels=arguments[6];
          if(pixels&&(pixels instanceof Uint8Array||pixels instanceof Uint8ClampedArray)&&pixels.length>=4){
            perturbPixels(pixels,cfg.seeds.webgl);
          }
          return res;
        };
      });
    }
  };
  patchWebGl(win.WebGLRenderingContext&&win.WebGLRenderingContext.prototype);
  patchWebGl(win.WebGL2RenderingContext&&win.WebGL2RenderingContext.prototype);

  // 5. WebAudio Deterministic Noise (WeakSet dedup + copyFromChannel parity)
  if(cfg.audioNoise){
    const seenAudio=new WeakSet();
    const audioBufProto=win.AudioBuffer&&win.AudioBuffer.prototype;
    wrapMethod(audioBufProto,'getChannelData',function(orig){
      return function getChannelData(){
        const buf=orig.apply(this,arguments);
        if(buf&&typeof buf.length==='number'&&!seenAudio.has(buf)){
          seenAudio.add(buf);
          for(let i=0;i<buf.length;i+=64){
            buf[i]+=signedDelta(cfg.seeds.audio,i,1e-7);
          }
        }
        return buf;
      };
    });
    wrapMethod(audioBufProto,'copyFromChannel',function(orig){
      return function copyFromChannel(dest,channel,start){
        const r=orig.apply(this,arguments);
        if(dest&&typeof dest.length==='number'){
          const offset=Number(start)||0;
          for(let i=0;i<dest.length;i++){
            const sampleIdx=i+offset;
            if((sampleIdx&63)===0)dest[i]+=signedDelta(cfg.seeds.audio,sampleIdx,1e-7);
          }
        }
        return r;
      };
    });
    wrapMethod(win.AnalyserNode&&win.AnalyserNode.prototype,'getFloatFrequencyData',function(orig){
      return function getFloatFrequencyData(arr){
        const r=orig.apply(this,arguments);
        if(arr&&typeof arr.length==='number'){
          for(let i=0;i<arr.length;i+=8){
            if(Number.isFinite(arr[i]))arr[i]+=signedDelta(cfg.seeds.audio^0x517cc1b7,i,1e-5);
          }
        }
        return r;
      };
    });
  }

  // 6. DOM ClientRects Sub-pixel Noise (preserves right-left===width & bottom-top===height)
  if(cfg.rectsNoise){
    const adjustRect=function(r){
      if(!r||typeof r.width!=='number'||typeof r.height!=='number')return r;
      const key=((Math.round(r.width*100)&0xffff)<<16)^(Math.round(r.height*100)&0xffff);
      const dx=signedDelta(cfg.seeds.rects,key,0.0004);
      const dy=signedDelta(cfg.seeds.rects^0x6a09e667,key,0.0004);
      const x=(typeof r.x==='number'?r.x:r.left)+dx;
      const y=(typeof r.y==='number'?r.y:r.top)+dy;
      const w=r.width;
      const h=r.height;
      if(typeof win.DOMRect==='function'){
        try{return new win.DOMRect(x,y,w,h);}catch(_){}
      }
      return {
        x:x,y:y,width:w,height:h,top:y,left:x,right:x+w,bottom:y+h,
        toJSON:function(){return {x:x,y:y,width:w,height:h,top:y,left:x,right:x+w,bottom:y+h};}
      };
    };
    const adjustRectList=function(list){
      if(!list||typeof list.length!=='number')return list;
      const out=[];
      for(let i=0;i<list.length;i++)out.push(adjustRect(list[i]));
      out.item=markNative(function item(idx){return out[idx]||null;},'item');
      return out;
    };
    for(const proto of [win.Element&&win.Element.prototype,win.Range&&win.Range.prototype]){
      wrapMethod(proto,'getBoundingClientRect',function(orig){
        return function getBoundingClientRect(){return adjustRect(orig.apply(this,arguments));};
      });
      wrapMethod(proto,'getClientRects',function(orig){
        return function getClientRects(){return adjustRectList(orig.apply(this,arguments));};
      });
    }
  }

  // 7. Font Measure Noise
  if(cfg.fontNoise){
    wrapMethod(win.CanvasRenderingContext2D&&win.CanvasRenderingContext2D.prototype,'measureText',function(orig){
      return function measureText(text){
        const m=orig.apply(this,arguments);
        if(m&&typeof m.width==='number'){
          const key=strHash32(cfg.seeds.font,(this&&this.font?String(this.font):'')+'|'+String(text));
          const nw=m.width+signedDelta(cfg.seeds.font,key,0.0002);
          try{Object.defineProperty(m,'width',{value:nw,enumerable:true,configurable:true});}catch(_){}
        }
        return m;
      };
    });
  }

  // 8. MediaDevices Enumeration
  const mdProto=(win.MediaDevices&&win.MediaDevices.prototype)||(win.navigator&&win.navigator.mediaDevices);
  if(mdProto&&typeof mdProto.enumerateDevices==='function'){
    wrapMethod(mdProto,'enumerateDevices',function(){
      return function enumerateDevices(){
        const list=cfg.media.map(function(d){
          const item={
            deviceId:d.deviceId,
            kind:d.kind,
            label:d.label,
            groupId:d.groupId,
            toJSON:markNative(function toJSON(){
              return {deviceId:d.deviceId,kind:d.kind,label:d.label,groupId:d.groupId};
            },'toJSON')
          };
          return Object.freeze(item);
        });
        return Promise.resolve(list);
      };
    });
  }

  // 9. WebRTC Disabled Guard
  if(cfg.disableWebRtc){
    for(const name of ['RTCPeerConnection','webkitRTCPeerConnection','mozRTCPeerConnection','RTCDataChannel','RTCSessionDescription','RTCIceCandidate']){
      try{
        Object.defineProperty(win,name,{value:undefined,writable:true,enumerable:false,configurable:true});
      }catch(_){}
    }
  }

  // 10. Same-origin iframe propagation
  const iframeProto=win.HTMLIFrameElement&&win.HTMLIFrameElement.prototype;
  if(iframeProto){
    const descCW=Object.getOwnPropertyDescriptor(iframeProto,'contentWindow');
    if(descCW&&typeof descCW.get==='function'){
      const origCW=descCW.get;
      defineGetter(iframeProto,'contentWindow',function(){
        const cw=origCW.call(this);
        try{if(cw)applyToWindow(cw);}catch(_){}
        return cw;
      });
    }
    const descCD=Object.getOwnPropertyDescriptor(iframeProto,'contentDocument');
    if(descCD&&typeof descCD.get==='function'){
      const origCD=descCD.get;
      defineGetter(iframeProto,'contentDocument',function(){
        const cd=origCD.call(this);
        try{if(cd&&cd.defaultView)applyToWindow(cd.defaultView);}catch(_){}
        return cd;
      });
    }
  }
}
applyToWindow(typeof globalThis!=='undefined'?globalThis:this);
})(__CONFIG_JSON__);
"#;
