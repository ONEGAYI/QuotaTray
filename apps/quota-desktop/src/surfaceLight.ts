/** 在控件矩形内折射一次；使用独立的非交互层，不影响焦点、溢出提示和 React 子节点。 */
export function installSurfaceLight() {
  const root = document.documentElement;
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
  const press = (event: PointerEvent) => {
    if (event.button !== 0 || reduced.matches || root.dataset.qtMotion === "still") return;
    const target = event.target instanceof Element ? event.target.closest("button") : null;
    if (!target || target.matches(':disabled,[aria-disabled="true"],.qt-window-control') ||
        !target.animate) return;
    const rect = target.getBoundingClientRect();
    const surface = document.createElement("div");
    surface.setAttribute("aria-hidden", "true");
    surface.className = "qt-press-light";
    Object.assign(surface.style, {
      left: rect.left+"px", top: rect.top+"px", width: rect.width+"px", height: rect.height+"px",
      borderRadius: getComputedStyle(target).borderRadius,
    });
    const x = event.clientX-rect.left, y = event.clientY-rect.top;
    const r = Math.hypot(Math.max(x,rect.width-x),Math.max(y,rect.height-y));
    const wave = document.createElement("i");
    Object.assign(wave.style,{width:r*2+"px", height:r*2+"px",left:x-r+"px",top:y-r+"px"});
    surface.append(wave);
    document.body.append(surface);
    const motion = wave.animate([
      {transform:"scale(.04)",opacity:.65},
      {transform:"scale(1)",opacity:0},
    ], { duration: root.dataset.qtMotion === "silk" ? 480 : 380, easing:"cubic-bezier(.18,.84,.28,1)" });
    const clear = () => surface.remove();
    void motion.finished.then(clear,clear);
  };
  document.addEventListener("pointerdown", press, true);
  return () => document.removeEventListener("pointerdown", press, true);
}
