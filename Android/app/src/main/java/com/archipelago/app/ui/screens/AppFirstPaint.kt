package com.archipelago.app.ui.screens

/** Wait for app content, then let WebView acknowledge its rasterized frame.
 * A committed empty HTML shell is not a usable app surface. */
internal fun appFirstPaintScript(generation: Long): String = """
(function () {
  if (window !== window.top) return;
  if (window.__archipelagoFirstPaint) window.__archipelagoFirstPaint.disconnect();
  var done = false, active = true;
  function visible(el) {
    var r = el.getBoundingClientRect();
    var s = getComputedStyle(el);
    if (r.width <= 0 || r.height <= 0 || s.visibility !== 'visible') return false;
    for (var parent = el; parent; parent = parent.parentElement) {
      var style = getComputedStyle(parent);
      if (style.display === 'none' || Number(style.opacity) === 0) return false;
    }
    return true;
  }
  function ready() {
    if (!active || done || !document.body) return;
    var body = document.body;
    var content = false;
    var walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
    var text;
    while ((text = walker.nextNode())) {
      if (!text.textContent.trim() || !text.parentElement || !visible(text.parentElement)) continue;
      var range = document.createRange();
      range.selectNodeContents(text);
      if (Array.from(range.getClientRects()).some(function(r) { return r.width > 0 && r.height > 0; })) {
        content = true;
        break;
      }
    }
    if (!content) content = Array.from(body.querySelectorAll('img,svg,canvas,video,input,button')).some(function(el) {
      return visible(el) && (el.tagName !== 'IMG' || (el.complete && el.naturalWidth > 0));
    });
    if (!content) return;
    done = true;
    detach();
    requestAnimationFrame(function () { requestAnimationFrame(function () {
      if (active && window.ArchipelagoSurface) window.ArchipelagoSurface.pageReady('$generation');
    }); });
  }
  var observer = new MutationObserver(ready);
  var events = ['load', 'animationend', 'animationcancel', 'transitionend', 'transitioncancel'];
  function detach() {
    observer.disconnect();
    events.forEach(function(event) { document.removeEventListener(event, ready, true); });
    window.removeEventListener('resize', ready);
  }
  window.__archipelagoFirstPaint = {disconnect:function(){active=false;detach();}};
  observer.observe(document.documentElement, {childList:true,subtree:true,characterData:true,attributes:true,attributeFilter:['class','style','hidden']});
  events.forEach(function(event) { document.addEventListener(event, ready, true); });
  window.addEventListener('resize', ready);
  ready();
})();
""".trimIndent()
