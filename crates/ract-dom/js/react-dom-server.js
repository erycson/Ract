function renderToHtml(node) {
  if (node == null || typeof node === 'boolean') return '';
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(renderToHtml).join('');
  if (typeof node === 'object') {
    if (typeof node.type === 'function') {
      return renderToHtml(node.type(node.props || {}));
    }
    if (typeof node.type === 'string') {
      const props = node.props || {};
      const attrs = Object.keys(props)
        .filter((k) => k !== 'children' && k !== 'key' && k !== 'ref' && props[k] != null && typeof props[k] !== 'function')
        .map((k) => {
          const name = k === 'className' ? 'class' : k;
          const val = typeof props[k] === 'object' ? JSON.stringify(props[k]) : String(props[k]);
          return `${name}="${val.replace(/"/g, '&quot;')}"`;
        })
        .join(' ');
      const open = attrs ? `<${node.type} ${attrs}>` : `<${node.type}>`;
      const inner = renderToHtml(props.children);
      return `${open}${inner}</${node.type}>`;
    }
    if (node.props && node.props.children != null) {
      return renderToHtml(node.props.children);
    }
  }
  return '';
}

export function renderToStaticMarkup(element) {
  return renderToHtml(element);
}

export function renderToString(element) {
  return renderToHtml(element);
}

export default { renderToStaticMarkup, renderToString };
