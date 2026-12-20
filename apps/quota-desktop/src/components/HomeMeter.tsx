import { Component, createRef, useId } from "react";

interface MeterProps {
  percent: number;
  ring: boolean;
  label: string;
  alert: boolean;
}

type Point = [number, number];
interface Shape {
  points: Point[];
  width: number;
}

// 同一组采样点对应直条和圆环上的同一份额。形变途中不重新挂载标记或在终点预画第二条。
function shape(ring: boolean, rect: DOMRect): Shape {
  const { left, top, width, height } = rect;
  const diameter = Math.min(width, height);
  const stroke = ring ? diameter * .064 : height;
  const radius = diameter * .405;
  const points = Array.from({ length: 101 }, (_, i): Point => {
    const angle = 2 * Math.PI * i / 100;
    return ring
      ? [left + width / 2 + radius * Math.sin(angle), top + height / 2 - radius * Math.cos(angle)]
      : [left + width * i / 100, top + height / 2];
  });
  return { points, width: stroke };
}

class PrismStroke extends Component<MeterProps & { id: string }> {
  private svg = createRef<SVGSVGElement>();
  private frame = 0;
  private current?: Shape;

  private level() { return Math.min(100, Math.max(0, this.props.percent)); }

  getSnapshotBeforeUpdate(prev: MeterProps) {
    const svg = this.svg.current;
    if (!svg || prev.ring === this.props.ring) return null;
    if (this.frame && this.current) return this.current;
    const rect = svg.getBoundingClientRect();
    return rect.width ? shape(prev.ring, rect) : null;
  }

  componentDidUpdate(prev: MeterProps, _: unknown, start: Shape | null) {
    if (prev.ring === this.props.ring) return;
    this.stop();
    const svg = this.svg.current;
    const motion = document.documentElement.dataset.qtMotion;
    if (!svg || !start || motion === "still" || window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) return;
    // 首帧等待父容器恢复滚动位置再读取终点，隐藏期间没有可见的目的条。
    svg.style.visibility = "hidden";
    this.frame = requestAnimationFrame(now => {
      const rect = svg.getBoundingClientRect();
      svg.style.visibility = "";
      if (!rect.width || !rect.height) return this.stop();
      const end = shape(this.props.ring, rect);
      const paths = svg.querySelectorAll("path");
      const duration = motion === "silk" ? 410 : 560;
      svg.dataset.flying = "";
      const draw = (time: number) => {
        const t = Math.min(1, (time - now) / duration);
        if (t >= 1) return this.stop();
        const p = 1 - Math.pow(1 - t, 3.5);
        const lift = Math.sin(Math.PI * p) * 31;
        const mix = (a: number, b: number) => a + (b - a) * p;
        const points = end.points.map(([x, y], i): Point => [
          mix(start.points[i][0], x),
          mix(start.points[i][1], y) - lift * Math.sin(i * Math.PI / 100),
        ]);
        const width = mix(start.width, end.width);
        this.current = { points, width };
        const commands = points.map(([x, y], i) =>
          (i ? "L" : "M") + ((x - rect.left) * 100 / rect.width).toFixed(3) + " " +
          ((y - rect.top) * 100 / rect.height).toFixed(3));
        paths.forEach(path => {
          const level = path.hasAttribute("data-home-ink") ? this.level() : 100;
          const full = Math.floor(level);
          let d = commands.slice(0, full + 1).join("");
          if (full < level) {
            const [x, y] = points[full];
            const [nextX, nextY] = points[full + 1];
            d += "L" + (x + (nextX - x) * (level - full) - rect.left) * 100 / rect.width
              + " " + (y + (nextY - y) * (level - full) - rect.top) * 100 / rect.height;
          }
          path.setAttribute("d", d);
          path.style.strokeWidth = String(width);
        });
        this.frame = requestAnimationFrame(draw);
      };
      draw(now);
    });
  }

  componentWillUnmount() {
    cancelAnimationFrame(this.frame);
  }

  private stop() {
    cancelAnimationFrame(this.frame);
    this.frame = 0;
    this.current = undefined;
    const svg = this.svg.current;
    if (!svg) return;
    svg.style.visibility = "";
    delete svg.dataset.flying;
    svg.querySelectorAll("path").forEach(path => {
      path.setAttribute("d", this.geometry(path.hasAttribute("data-home-ink") ? this.level() : 100));
      path.style.strokeWidth = "";
    });
  }

  // 不使用 dasharray：非等比缩放下 non-scaling-stroke 会以 CSS 像素重复虚线。
  private geometry(level = 100) {
    if (!this.props.ring) return "M0 50 H" + level;
    if (level === 100) return "M50 9.5 A40.5 40.5 0 1 1 50 90.5 A40.5 40.5 0 1 1 50 9.5";
    const angle = level * Math.PI / 50;
    return `M50 9.5 A40.5 40.5 0 ${level > 50 ? 1 : 0} 1 ${50 + 40.5 * Math.sin(angle)} ${50 - 40.5 * Math.cos(angle)}`;
  }

  render() {
    const { id, alert, label, ring } = this.props;
    const level = this.level();
    return <svg ref={this.svg} className="qt-home-meter" data-shape={ring ? "ring" : "bar"}
      viewBox="0 0 100 100" preserveAspectRatio="none" fill="none" strokeLinecap="round"
      aria-label={label} role="meter" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Number(level.toFixed(2))}>
      <defs>
        <linearGradient id={id} gradientUnits="userSpaceOnUse" x1="0" x2={ring ? 100 : level || 1} y1="0" y2={ring ? 62 : 0}>
          <stop stopColor="var(--qt-accent-strong)" />
          <stop offset=".32" stopColor="var(--qt-jade,var(--qt-accent))" />
          <stop offset=".63" stopColor="var(--qt-mint,var(--qt-success))" />
          <stop offset=".84" stopColor="var(--qt-gold,var(--qt-warning))" />
          <stop offset="1" stopColor="var(--qt-accent)" />
        </linearGradient>
      </defs>
      <path d={this.geometry()} stroke="var(--qt-border)" vectorEffect={ring ? undefined : "non-scaling-stroke"} />
      <path data-home-ink="" d={this.geometry(level)} stroke={alert ? "var(--qt-danger)" : `url(#${id})`}
        vectorEffect={ring ? undefined : "non-scaling-stroke"} opacity={level === 0 ? 0 : 1} />
    </svg>;
  }
}

export function HomeMeter(props: MeterProps) {
  const id = useId();
  return <PrismStroke {...props} id={id} />;
}
