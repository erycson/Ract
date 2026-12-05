function App() {
  const [text, setText] = React.useState<string>("");
  const [items, setItems] = React.useState<string[]>([
    "Sem WebView / Chromium",
    "Transpilador TSX/JSX nativo em Rust (oxc)",
    "Motor JS em Rust (boa_engine) + wgpu SDF",
  ]);

  function addItem() {
    if (text.trim().length > 0) {
      setItems([...items, text.trim()]);
      setText("");
    }
  }

  return (
    <div className="page">
      <div className="card">
        <h1 className="title">Ract TSX + React Compat</h1>
        <p className="subtitle">
          Escreva em TSX puro e rode nativamente sem WebView
        </p>

        <input
          id="todo-input"
          className="input"
          value={text}
          placeholder="Digite uma tarefa (com acentos!)..."
          onChange={(e: { target: { value: string } }) => setText(e.target.value)}
        />

        <div className="row">
          <button className="btn-primary" onClick={addItem}>
            Adicionar
          </button>
          <button className="btn-secondary" onClick={() => setItems([])}>
            Limpar
          </button>
        </div>

        <Ract.ScrollView id="todo-scroll" className="list">
          {items.map((item, idx) => (
            <div key={idx} className="list-item">
              {`${idx + 1}. ${item}`}
            </div>
          ))}
        </Ract.ScrollView>
      </div>
    </div>
  );
}

ReactDOM.createRoot(document.getElementById("root")).render(<App />);
