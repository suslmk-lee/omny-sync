import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./index.css";

/**
 * Last line of defence: if a screen throws while drawing, show what happened and a way
 * back, instead of leaving the user with an empty window.
 */
class Crash extends React.Component<{ children: React.ReactNode }, { error: Error | null }> {
  state = { error: null as Error | null };
  static getDerivedStateFromError(error: Error) {
    return { error };
  }
  render() {
    if (!this.state.error) return this.props.children;
    return (
      <div role="alert" className="mx-auto mt-24 max-w-lg rounded-lg border border-red-200 bg-white p-6 text-slate-900">
        <h1 className="text-base font-semibold">화면을 표시하지 못했습니다</h1>
        <p className="mt-2 text-sm text-slate-600">동기화와 저장된 데이터에는 영향이 없습니다. 다시 불러와도 같은 문제가 나면 아래 내용을 알려 주세요.</p>
        <pre className="mt-3 max-h-32 overflow-auto whitespace-pre-wrap rounded bg-slate-50 p-3 text-xs text-slate-700">{String(this.state.error.stack ?? this.state.error)}</pre>
        <button className="mt-4 h-9 rounded bg-blue-600 px-3 text-sm font-medium text-white hover:bg-blue-700" onClick={() => location.reload()}>다시 불러오기</button>
      </div>
    );
  }
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <Crash>
      <App />
    </Crash>
  </React.StrictMode>,
);
