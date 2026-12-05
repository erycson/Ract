//! Pure-Rust TSX/JSX/TypeScript transpiler powered by `oxc`.
//!
//! Converts `.tsx`, `.jsx`, `.ts`, and `.js` source code into clean ES2020 JavaScript
//! using `React.createElement` / `React.Fragment` without Node.js or external tools.

use std::path::Path;

use oxc_allocator::Allocator;
use oxc_ast::ast::{ArrowFunctionBody, ArrowFunctionExpression, ThisExpression};
use oxc_ast_visit::{walk, Visit};
use oxc_codegen::Codegen;
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::{GetSpan, SourceType};
use oxc_transformer::{JsxOptions, JsxRuntime, TransformOptions, Transformer};

/// Boa 0.22 keeps the receiver alive for the closest arrow that uses it.
/// Mark intervening arrows too so a nested arrow can resolve the same receiver.
pub fn preserve_nested_arrow_receivers(source: &str) -> std::borrow::Cow<'_, str> {
    if !source.contains("=>") || !source.contains("this") {
        return source.into();
    }
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::script()).parse();
    if !parsed.diagnostics.is_empty() {
        return source.into();
    }
    let mut visitor = ArrowReceivers::default();
    visitor.visit_program(&parsed.program);
    if visitor.insertions.is_empty() {
        return source.into();
    }
    visitor.insertions.sort_by_key(|&(offset, _)| offset);
    let mut output = String::with_capacity(source.len());
    let mut cursor = 0;
    for (offset, insertion) in visitor.insertions {
        let offset = offset as usize;
        output.push_str(&source[cursor..offset]);
        output.push_str(insertion);
        cursor = offset;
    }
    output.push_str(&source[cursor..]);
    output.into()
}

#[derive(Default)]
struct ArrowReceivers {
    needs_receiver: Vec<bool>,
    insertions: Vec<(u32, &'static str)>,
}

impl<'a> Visit<'a> for ArrowReceivers {
    fn visit_this_expression(&mut self, _: &ThisExpression) {
        let enclosing = self.needs_receiver.len().saturating_sub(1);
        self.needs_receiver[..enclosing].fill(true);
    }

    fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
        self.needs_receiver.push(false);
        walk::walk_arrow_function_expression(self, arrow);
        if self.needs_receiver.pop() != Some(true) {
            return;
        }
        // The unreachable expression participates in scope analysis without
        // reading the receiver before the original code would have read it.
        match &arrow.body {
            ArrowFunctionBody::FunctionBody(body) => {
                let offset = body
                    .directives
                    .last()
                    .map_or(body.span.start + 1, |d| d.span.end);
                self.insertions.push((offset, ";if(0)this;"));
            }
            expression => {
                let span = expression.span();
                self.insertions.push((span.start, "(0&&this,"));
                self.insertions.push((span.end, ")"));
            }
        }
    }
}

pub fn transpile(source: &str, filename: &str) -> Result<String, String> {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(filename).unwrap_or_else(|_| SourceType::tsx());

    let parsed = Parser::new(&allocator, source, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        let msgs: Vec<String> = parsed.diagnostics.iter().map(|e| e.to_string()).collect();
        return Err(format!("TSX/JSX parse error(s):\n{}", msgs.join("\n")));
    }

    let mut program = parsed.program;
    let semantic = SemanticBuilder::new().build(&program);
    if !semantic.diagnostics.is_empty() {
        let msgs: Vec<String> = semantic.diagnostics.iter().map(|e| e.to_string()).collect();
        return Err(format!("TSX/JSX semantic error(s):\n{}", msgs.join("\n")));
    }

    let scoping = semantic.semantic.into_scoping();
    let mut options = TransformOptions::default();
    options.jsx = JsxOptions {
        runtime: JsxRuntime::Classic,
        pragma: Some("React.createElement".to_string()),
        pragma_frag: Some("React.Fragment".to_string()),
        ..Default::default()
    };

    let ret = Transformer::new(&allocator, Path::new(filename), &options)
        .build_with_scoping(scoping, &mut program);
    if !ret.diagnostics.is_empty() {
        let msgs: Vec<String> = ret.diagnostics.iter().map(|e| e.to_string()).collect();
        return Err(format!("TSX/JSX transform error(s):\n{}", msgs.join("\n")));
    }

    Ok(Codegen::new().build(&program).code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transpiles_tsx_with_types_and_fragments() {
        let tsx = r#"
            interface Props { title: string; count: number }
            function Card({ title, count }: Props) {
                return (
                    <>
                        <div className="card">
                            <h1>{title}</h1>
                            <span>{count}</span>
                        </div>
                    </>
                );
            }
        "#;
        let js = transpile(tsx, "Card.tsx").expect("TSX transpile should succeed");
        assert!(!js.contains("interface Props"));
        assert!(js.contains("React.createElement"));
        assert!(js.contains("React.Fragment"));
    }

    #[test]
    fn transpiles_jsx_file() {
        let jsx = r#"
            function Btn() {
                return <button onClick={() => console.log("ok")}>Click</button>;
            }
        "#;
        let js = transpile(jsx, "Btn.jsx").expect("JSX transpile should succeed");
        assert!(js.contains("React.createElement(\"button\""));
    }
}
