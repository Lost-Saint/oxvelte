//! Parses the JavaScript of a template after its markup is parsed: fills in the
//! typed expressions of attributes, and reports syntax errors in any `{...}`.

use super::expression::{parse_template_expression, unwrap_template_expression};
use super::{scanner, syntax_error};
use crate::ast::{
    Attribute, AttributeMeta, AttributeValue, AttributeValuePart, Fragment, TemplateNode,
};
use oxc::allocator::{Allocator, CloneIn};
use oxc::ast::ast::Expression;
use oxc::parser::{Parser, Source};
use oxc::span::{SourceType, Span};
use oxc_diagnostics::OxcDiagnostic;

pub(super) fn parse_expressions<'a>(
    source: &str,
    fragment: &mut Fragment<'a>,
    allocator: &'a Allocator,
) -> Vec<OxcDiagnostic> {
    let mut pass = ExpressionPass {
        source,
        allocator,
        errors: Vec::new(),
    };
    pass.nodes(&mut fragment.nodes);
    pass.errors
}

struct ExpressionPass<'s, 'a> {
    source: &'s str,
    allocator: &'a Allocator,
    errors: Vec<OxcDiagnostic>,
}

impl<'a> ExpressionPass<'_, 'a> {
    fn nodes(&mut self, nodes: &mut [TemplateNode<'a>]) {
        for node in nodes {
            self.node(node);
        }
    }

    fn optional_fragment(&mut self, fragment: &mut Option<Fragment<'a>>) {
        if let Some(fragment) = fragment {
            self.nodes(&mut fragment.nodes);
        }
    }

    fn node(&mut self, node: &mut TemplateNode<'a>) {
        match node {
            TemplateNode::Element(element) => {
                for (attribute, meta) in element.attributes.iter().zip(&mut element.attribute_meta)
                {
                    self.attribute(attribute, meta);
                }
                self.nodes(&mut element.children);
            }
            TemplateNode::MustacheTag(tag) => {
                if tag.expression_ast.is_none() {
                    self.expression(tag.expression_span);
                }
            }
            TemplateNode::RawMustacheTag(tag) => {
                self.expression(tag.expression_span);
            }
            TemplateNode::RenderTag(tag) => {
                self.expression(tag.expression_span);
            }
            TemplateNode::ConstTag(tag) => self.wrapped("const ", tag.declaration_span, ""),
            TemplateNode::IfBlock(block) => {
                // `{:else}` is an `IfBlock` without a test.
                if block.elseif || !block.test.is_empty() {
                    self.expression(block.test_span);
                }
                self.nodes(&mut block.consequent.nodes);
                if let Some(alternate) = &mut block.alternate {
                    self.node(alternate);
                }
            }
            TemplateNode::EachBlock(block) => {
                self.expression(block.expression_span);
                if !block.context.is_empty() {
                    self.pattern(block.context_span);
                }
                if let Some(key) = block.key_span {
                    self.expression(key);
                }
                self.nodes(&mut block.body.nodes);
                self.optional_fragment(&mut block.fallback);
            }
            TemplateNode::AwaitBlock(block) => {
                self.expression(block.expression_span);
                let bindings = [block.then_binding_span, block.catch_binding_span];
                for binding in bindings.into_iter().flatten() {
                    self.pattern(binding);
                }
                self.optional_fragment(&mut block.pending);
                self.optional_fragment(&mut block.then);
                self.optional_fragment(&mut block.catch);
            }
            TemplateNode::KeyBlock(block) => {
                self.expression(block.expression_span);
                self.nodes(&mut block.body.nodes);
            }
            TemplateNode::SnippetBlock(block) => {
                if let Some(parameters) = block.params_span {
                    self.wrapped("function f(", parameters, ") {}");
                }
                self.nodes(&mut block.body.nodes);
            }
            // The template parser checks the last two itself.
            TemplateNode::Text(_)
            | TemplateNode::Comment(_)
            | TemplateNode::DebugTag(_)
            | TemplateNode::DeclarationTag(_) => {}
        }
    }

    fn attribute(&mut self, attribute: &Attribute, meta: &mut AttributeMeta<'a>) {
        let value = match attribute {
            Attribute::NormalAttribute { value, .. } | Attribute::Directive { value, .. } => value,
            Attribute::Spread { .. } => {
                if let Some(span) = meta.expression_span {
                    self.expression(span);
                }
                return;
            }
        };
        match value {
            AttributeValue::Expression(_) => {
                if let Some(span) = meta.expression_span {
                    meta.expression_ast = self.expression(span);
                }
            }
            AttributeValue::Concat(parts) => {
                for (part, part_meta) in parts.iter().zip(&mut meta.parts) {
                    if let (AttributeValuePart::Expression(_), Some(span)) =
                        (part, part_meta.expression_span)
                    {
                        part_meta.expression_ast = self.expression(span);
                    }
                }
            }
            AttributeValue::Static(_) | AttributeValue::True => {}
        }
    }

    fn text(&self, span: Span) -> &str {
        &self.source[span.start as usize..span.end as usize]
    }

    /// Parse the expression at `span`, or report why it doesn't parse.
    fn expression(&mut self, span: Span) -> Option<&'a Expression<'a>> {
        let text = self.text(span);
        if scanner::is_blank_or_comments(text) {
            return None;
        }
        // Rules compare spans with the trimmed text.
        let start = span.start + (text.len() - text.trim_start().len()) as u32;
        let text = text.trim();
        let result = parse_template_expression(text, self.allocator);
        if !result.diagnostics.has_errors()
            && let Some(expression) = unwrap_template_expression(&result)
        {
            return Some(self.allocator.alloc(expression.clone_in(self.allocator)));
        }
        // Parse the text on its own, or the message could be about our wrapper.
        let allocator = Allocator::default();
        let result = Source::from_str(text, SourceType::ts(), &allocator).parse_expression();
        match result.as_ref().err().and_then(|errors| errors.first()) {
            Some(error) => self.report(error, 0, Span::new(start, span.end)),
            None => self
                .errors
                .push(syntax_error("Unexpected token", start as usize)),
        }
        None
    }

    /// A binding such as `item` or `{ a, b = 1 }`.
    fn pattern(&mut self, span: Span) {
        self.wrapped("let ", span, " = x;");
    }

    /// Parse the text at `span` as a part of the statement around it.
    fn wrapped(&mut self, prefix: &str, span: Span, suffix: &str) {
        let text = self.text(span);
        if scanner::is_blank_or_comments(text) {
            return;
        }
        let allocator = Allocator::default();
        // The newline ends a trailing `//` comment.
        let statement = format!("{prefix}{text}\n{suffix}");
        let result = Parser::new(&allocator, &statement, SourceType::ts()).parse();
        if let Some(error) = result.diagnostics.errors().next() {
            self.report(error, prefix.len() as u32, span);
        }
    }

    /// Move an error in generated code, where the text at `span` starts at
    /// `prefix_len`, to its place in the source.
    fn report(&mut self, error: &OxcDiagnostic, prefix_len: u32, span: Span) {
        let offset = error.labels.first().map_or(0, |label| label.offset());
        let position = (span.start + offset.saturating_sub(prefix_len)).min(span.end);
        // The parser only saw a part of the file.
        let message = error
            .to_string()
            .replace("`EOF`", "the end of the expression");
        self.errors.push(syntax_error(message, position as usize));
    }
}
