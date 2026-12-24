// Rows of 28px, from the top, each inside a box that hears clicks. Only the rows 6 and 8 are enabled.
function App() {
    const [log, setLog] = React.useState("");
    const add = (what) => () => setLog((log) => log + " " + what);
    const row = { width: 200, height: 28, margin: 0, padding: 0 };
    const none = { margin: 0, padding: 0, borderWidth: 0 };
    return <div onClick={add("outer")} style={{ width: 200 }}>
        <button style={row} disabled onClick={add("button")}>Button</button>
        <input style={row} disabled autoFocus value="input" onChange={add("input")} onKeyDown={add("key")} />
        <textarea style={row} disabled defaultValue="area" onChange={add("area")} />
        <select style={row} disabled value="a" onChange={add("select")}><option value="a">First</option><option value="b">Second</option></select>
        <input style={row} type="checkbox" disabled onChange={add("check")} />
        <fieldset disabled style={none}>
            <div style={none}><button style={row} onClick={add("in fieldset")}>In</button></div>
            <legend style={none}><button style={row} onClick={add("legend")}>Legend</button></legend>
            <legend style={none}><button style={row} onClick={add("second legend")}>Second legend</button></legend>
        </fieldset>
        <button style={row} disabled={false} onClick={add("enabled")}>Enabled</button>
        <div style={row}>{`Log${log}.`}</div>
    </div>;
}
