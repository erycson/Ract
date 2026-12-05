function App() {
  const [text, setText] = React.useState("");
  const [items, setItems] = React.useState([
    "Sem WebView / Chromium",
    "Motor JS puro em Rust (boa_engine)",
    "Renderizado via wgpu + SDF",
  ]);

  function addItem() {
    if (text.trim().length > 0) {
      setItems([...items, text.trim()]);
      setText("");
    }
  }

  return React.createElement(
    "div",
    { className: "page" },
    React.createElement(
      "div",
      { className: "card" },
      React.createElement("h1", { className: "title" }, "Ract JS + React Compat"),
      React.createElement(
        "p",
        { className: "subtitle" },
        "Projeto estilo React/Tauri rodando nativamente sem WebView"
      ),
      React.createElement("input", {
        id: "todo-input",
        className: "input",
        value: text,
        placeholder: "Digite uma tarefa (com acentos!)...",
        onChange: (e) => setText(e.target.value),
      }),
      React.createElement(
        "div",
        { className: "row" },
        React.createElement(
          "button",
          { className: "btn-primary", onClick: addItem },
          "Adicionar"
        ),
        React.createElement(
          "button",
          { className: "btn-secondary", onClick: () => setItems([]) },
          "Limpar"
        )
      ),
      React.createElement(
        Ract.ScrollView,
        { id: "todo-scroll", className: "list" },
        items.map((item, idx) =>
          React.createElement(
            "div",
            { key: idx, className: "list-item" },
            (idx + 1) + ". " + item
          )
        )
      )
    )
  );
}

ReactDOM.createRoot(document.getElementById("root")).render(
  React.createElement(App, null)
);
