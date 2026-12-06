import { Component, lazy, type ReactElement, type ReactNode } from "react";

type ErrorFrame = (feedback: ReactNode) => ReactNode;

class ChunkErrorBoundary extends Component<{
  children: () => ReactNode;
  resetLoad: () => void;
  frame?: ErrorFrame;
}, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() { return { failed: true }; }

  render() {
    if (!this.state.failed) return this.props.children();
    // 入口的字典本身可能尚未加载；应用启动后 html.lang 由 LangProvider 同步。
    const zh = (document.documentElement.lang || navigator.language).startsWith("zh");
    const feedback = <div className="qt-inline-error" role="alert">
      <p>{zh ? "暂时无法加载这部分内容。" : "This part of the app couldn’t load."}</p>
      <button type="button" className="qt-btn qt-btn-secondary" onClick={() => {
        this.props.resetLoad();
        this.setState({ failed: false });
      }}>{zh ? "重新加载" : "Retry"}</button>
    </div>;
    return this.props.frame ? this.props.frame(feedback) : feedback;
  }
}

/** React.lazy 缓存拒绝的 Promise；重试必须创建新的 lazy 类型，而不是重挂原节点。 */
export function lazyChunk<P extends object>(load: () => Promise<(props: P) => ReactElement | null>) {
  const create = () => lazy(async () => {
    const Content = await load();
    return { default: ({ input }: { input: P }) => <Content {...input} /> };
  });
  let View = create();
  return function Chunk({ chunkErrorFrame, ...props }: P & { chunkErrorFrame?: ErrorFrame }) {
    return <ChunkErrorBoundary frame={chunkErrorFrame} resetLoad={() => { View = create(); }}>
      {() => <View input={props as P} />}
    </ChunkErrorBoundary>;
  };
}
