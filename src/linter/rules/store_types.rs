//! Finds out whether an expression is a store, or a `ResolvedPathname` from
//! `$app/types`, from the types written in the code.
//!
//! Upstream asks the TypeScript checker. We follow annotations, initializers, return
//! values and imports of local files instead, and only answer "yes" when that is
//! certain. Everything we can't follow is [`Type::Unknown`], which is neither.

use super::component_model::{ComponentModel, Slot};
use super::sveltekit::{ancestors_with, read_json};
use crate::linter::component_program::ComponentProgram;
use oxc::allocator::Allocator;
use oxc::ast::AstKind;
use oxc::ast::ast::{
    Argument, ArrayExpressionElement, ArrowFunctionExpression, AssignmentTarget, BindingPattern,
    BreakStatement, CallExpression, ChainElement, ChainExpression, Declaration, ExportSpecifier,
    Expression, FormalParameters, Function, FunctionBody, IdentifierReference, MemberExpression,
    ObjectMethodKind, ObjectPropertyKind, ReturnStatement, Statement, StringLiteral,
    TSImportTypeQualifier, TSLiteral, TSMethodSignatureKind, TSSignature, TSType, TSTypeAnnotation,
    TSTypeName, VariableDeclarator,
};
use oxc::ast_visit::Visit;
use oxc::parser::Parser;
use oxc::semantic::{NodeId, Semantic, SymbolId};
use oxc::span::{GetSpan, SourceType, Span};
use oxc::syntax::operator::{BinaryOperator, LogicalOperator};
use oxc::syntax::scope::ScopeFlags;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::mem::{Discriminant, discriminant};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Files followed through imports in one chain.
const MAX_FILE_DEPTH: usize = 8;

#[derive(Debug, Clone)]
pub(super) enum Type {
    /// Not followed. Says nothing about the value.
    Unknown,
    /// `any` or `unknown` in the code, which also swallow the rest of a union.
    Any,
    Null,
    Undefined,
    Store,
    /// `ResolvedPathname` from `$app/types`, which `resolve()` returns.
    ResolvedPathname,
    Function(Rc<FunctionType>),
    Object(Rc<Vec<(String, Type)>>),
    Array(Rc<Type>),
    /// Built with [`Type::union`], which keeps it flat.
    Union(Rc<Vec<Type>>),
    Intersection(Rc<Vec<Type>>),
    /// `import * as module`.
    Module(Rc<ModuleRef>),
}

#[derive(Debug)]
pub(super) struct FunctionType {
    params: Vec<Type>,
    /// How many arguments a call may have.
    arity: RangeInclusive<usize>,
    returns: Type,
}

impl FunctionType {
    /// `arguments` is `None` when a spread hides how many there are.
    fn accepts(&self, arguments: Option<usize>) -> bool {
        arguments.is_none_or(|count| self.arity.contains(&count))
    }
}

#[derive(Debug)]
pub(super) struct ModuleRef {
    source: String,
    importer: Option<PathBuf>,
}

impl Type {
    /// A function that can be called with any number of arguments.
    fn any_function(returns: Type) -> Self {
        Self::Function(Rc::new(FunctionType {
            params: Vec::new(),
            arity: 0..=usize::MAX,
            returns,
        }))
    }

    /// One of these types. Nested unions are flattened and repeated types dropped, or
    /// a chain of `const b = test ? a : a` would double the work at each step.
    fn union(types: Vec<Type>) -> Self {
        let mut distinct = Vec::with_capacity(types.len());
        for ty in types {
            match ty {
                Self::Union(members) => distinct.extend(members.iter().cloned()),
                ty => distinct.push(ty),
            }
        }
        let mut seen = FxHashSet::default();
        distinct.retain(|ty| seen.insert(ty.identity()));
        match distinct.len() {
            1 => distinct.swap_remove(0),
            _ => Self::Union(Rc::new(distinct)),
        }
    }

    /// Equal for clones of the same type. Types that only look alike may differ.
    fn identity(&self) -> (Discriminant<Self>, usize) {
        let address = match self {
            Self::Unknown
            | Self::Any
            | Self::Null
            | Self::Undefined
            | Self::Store
            | Self::ResolvedPathname => 0,
            Self::Function(function) => Rc::as_ptr(function).addr(),
            Self::Object(members) => Rc::as_ptr(members).addr(),
            Self::Array(element) => Rc::as_ptr(element).addr(),
            Self::Union(types) | Self::Intersection(types) => Rc::as_ptr(types).addr(),
            Self::Module(module) => Rc::as_ptr(module).addr(),
        };
        (discriminant(self), address)
    }

    /// Whether this is a store. `consistent` needs every type of a union to be one.
    pub(super) fn is_store(&self, consistent: bool) -> bool {
        match self {
            Self::Store => true,
            Self::Union(_) if self.is_any() => false,
            Self::Union(types) if consistent => {
                !types.is_empty() && types.iter().all(|t| t.is_store(true))
            }
            Self::Union(types) | Self::Intersection(types) => {
                types.iter().any(|t| t.is_store(consistent))
            }
            Self::Object(members) => members
                .iter()
                .any(|(name, member)| name == "subscribe" && member.is_store_subscribe()),
            _ => false,
        }
    }

    /// Whether this is a `ResolvedPathname`. With `allow_nullish`, `null`, `undefined`
    /// and unions of them with a `ResolvedPathname` count too.
    pub(super) fn is_resolved_pathname(&self, allow_nullish: bool) -> bool {
        match self {
            Self::ResolvedPathname => true,
            Self::Null | Self::Undefined => allow_nullish,
            Self::Union(types) => {
                !types.is_empty() && types.iter().all(|t| t.is_resolved_pathname(allow_nullish))
            }
            _ => false,
        }
    }

    /// Whether this is a `ResolvedPathname` once `null` and `undefined` are ruled out.
    fn is_nullable_pathname(&self) -> bool {
        self.clone().without_nullish().is_resolved_pathname(false)
    }

    fn is_nullish(&self) -> bool {
        matches!(self, Self::Null | Self::Undefined)
    }

    fn is_any(&self) -> bool {
        match self {
            Self::Any => true,
            Self::Union(types) => types.iter().any(Type::is_any),
            _ => false,
        }
    }

    /// A store's `subscribe` takes the `run` and `invalidate` callbacks.
    fn is_store_subscribe(&self) -> bool {
        matches!(self, Self::Function(function)
            if function.params.len() >= 2
                && function.params[..2].iter().all(Type::is_callable))
    }

    /// Whether this may be called.
    pub(super) fn is_callable(&self) -> bool {
        match self {
            Self::Function(_) => true,
            Self::Union(types) | Self::Intersection(types) => types.iter().any(Type::is_callable),
            _ => false,
        }
    }

    fn may_be_nullish(&self) -> bool {
        match self {
            Self::Unknown | Self::Any | Self::Null | Self::Undefined => true,
            Self::Union(types) => types.iter().any(Type::may_be_nullish),
            _ => false,
        }
    }

    fn without_nullish(self) -> Self {
        self.without(Self::is_nullish)
    }

    fn without(self, is_dropped: impl Fn(&Self) -> bool) -> Self {
        match self {
            Self::Union(types) => {
                Self::union(types.iter().filter(|t| !is_dropped(t)).cloned().collect())
            }
            ty if is_dropped(&ty) => Self::union(Vec::new()),
            ty => ty,
        }
    }

    fn element(&self) -> Self {
        match self {
            Self::Array(element) => (**element).clone(),
            Self::Union(types) => Self::union(types.iter().map(Type::element).collect()),
            _ => Self::Unknown,
        }
    }

    /// What a call with this many arguments gives.
    fn call(&self, arguments: Option<usize>) -> Self {
        match self {
            Self::Function(function) => function.returns.clone(),
            // Calling a nullish value is a type error, so it was ruled out before.
            Self::Union(types) => Self::union(
                types
                    .iter()
                    .filter(|t| !t.is_nullish())
                    .map(|t| t.call(arguments))
                    .collect(),
            ),
            // Overloads. We don't compare argument types, so any that fits may be used.
            Self::Intersection(types) => Self::union(
                types
                    .iter()
                    .filter(|t| match t {
                        Self::Function(function) => function.accepts(arguments),
                        Self::Object(_) => false,
                        _ => true,
                    })
                    .map(|t| t.call(arguments))
                    .collect(),
            ),
            _ => Self::Unknown,
        }
    }

    /// Whether this is known to have no member `name`.
    fn lacks(&self, name: &str) -> bool {
        match self {
            Self::Object(members) => members.iter().all(|(member, _)| member != name),
            Self::Intersection(types) => types.iter().all(|t| t.lacks(name)),
            _ => false,
        }
    }
}

/// Types of exports, by importing directory-resolved file and name.
type ExportCache = Rc<RefCell<FxHashMap<(PathBuf, String), Type>>>;

/// Works out types inside one file.
pub(super) struct TypeResolver<'c, 'a> {
    semantic: &'c Semantic<'a>,
    /// Set for the linted component, unset for imported files.
    component: Option<&'c ComponentModel<'a>>,
    /// Same, when the component was parsed as one program.
    program: Option<&'c ComponentProgram<'a>>,
    path: Option<PathBuf>,
    file_depth: usize,
    /// `Unknown` while a symbol is being worked out, so cycles end.
    symbols: RefCell<FxHashMap<SymbolId, Type>>,
    exports: ExportCache,
}

impl<'c, 'a> TypeResolver<'c, 'a> {
    pub(super) fn new(component: &'c ComponentModel<'a>, path: Option<&str>) -> Self {
        Self {
            semantic: component.semantic(),
            component: Some(component),
            program: None,
            path: path.map(PathBuf::from),
            file_depth: 0,
            symbols: RefCell::default(),
            exports: ExportCache::default(),
        }
    }

    pub(super) fn for_program(program: &'c ComponentProgram<'a>, path: Option<&str>) -> Self {
        Self {
            semantic: &program.semantic,
            component: None,
            program: Some(program),
            path: path.map(PathBuf::from),
            file_depth: 0,
            symbols: RefCell::default(),
            exports: ExportCache::default(),
        }
    }

    pub(super) fn expression(&self, expression: &Expression<'_>) -> Type {
        if let Some(member) = expression.as_member_expression() {
            return self.member(member);
        }
        match expression {
            Expression::Identifier(id) => self.identifier(id),
            Expression::NullLiteral(_) => Type::Null,
            Expression::ParenthesizedExpression(inner) => self.expression(&inner.expression),
            Expression::TSAsExpression(cast) => self.ts_type(&cast.type_annotation),
            Expression::TSTypeAssertion(cast) => self.ts_type(&cast.type_annotation),
            Expression::TSSatisfiesExpression(inner) => self.expression(&inner.expression),
            Expression::TSNonNullExpression(inner) => {
                self.expression(&inner.expression).without_nullish()
            }
            Expression::ChainExpression(chain) => {
                let value = match chain.expression.as_member_expression() {
                    Some(member) => self.member(member),
                    None => match &chain.expression {
                        ChainElement::CallExpression(call) => self
                            .expression(&call.callee)
                            .without_nullish()
                            .call(argument_count(call)),
                        _ => Type::Unknown,
                    },
                };
                if self.may_short_circuit(chain) {
                    Type::union(vec![value, Type::Undefined])
                } else {
                    value
                }
            }
            Expression::CallExpression(call) => {
                if let (Some(arguments), true) =
                    (&call.type_arguments, self.is_get_context(&call.callee))
                {
                    return arguments
                        .params
                        .first()
                        .map_or(Type::Unknown, |context| self.ts_type(context));
                }
                self.rune(call)
                    .unwrap_or_else(|| self.expression(&call.callee).call(argument_count(call)))
            }
            Expression::ArrowFunctionExpression(arrow) => {
                self.signature(&arrow.params, arrow.return_type.as_deref(), || {
                    if arrow.r#async {
                        Type::Unknown
                    } else if let Some(value) = arrow.get_expression() {
                        self.expression(value)
                    } else {
                        arrow
                            .get_function_body()
                            .map_or(Type::Unknown, |body| self.returned(body))
                    }
                })
            }
            Expression::FunctionExpression(function) => self.function(function),
            Expression::ObjectExpression(object) => {
                let mut members = Vec::new();
                let mut is_open = false;
                for property in &object.properties {
                    let (key, value) = match property {
                        ObjectPropertyKind::ObjectProperty(property) => {
                            (&property.key, self.expression(&property.value))
                        }
                        ObjectPropertyKind::MethodProperty(method)
                            if method.kind != ObjectMethodKind::Set =>
                        {
                            let function = self.function(&method.value);
                            let value = match method.kind {
                                ObjectMethodKind::Get => function.call(Some(0)),
                                _ => function,
                            };
                            (&method.key, value)
                        }
                        ObjectPropertyKind::MethodProperty(_)
                        | ObjectPropertyKind::SpreadProperty(_) => {
                            is_open = true;
                            continue;
                        }
                    };
                    if let Some(name) = key.static_name() {
                        members.push((name.display().to_string(), value));
                    }
                }
                object_type(members, is_open)
            }
            Expression::ArrayExpression(array) => {
                let elements = array
                    .elements
                    .iter()
                    .map(|element| match element {
                        ArrayExpressionElement::SpreadElement(spread) => {
                            self.expression(&spread.argument).element()
                        }
                        element => element
                            .as_expression()
                            .map_or(Type::Undefined, |element| self.expression(element)),
                    })
                    .collect();
                Type::Array(Rc::new(Type::union(elements)))
            }
            Expression::ConditionalExpression(conditional) => join(vec![
                self.branch(&conditional.consequent),
                self.branch(&conditional.alternate),
            ]),
            Expression::LogicalExpression(logical) => {
                let left = self.expression(&logical.left);
                let right = self.branch(&logical.right);
                match logical.operator {
                    LogicalOperator::Or | LogicalOperator::Coalesce if !left.may_be_nullish() => {
                        left
                    }
                    LogicalOperator::Or | LogicalOperator::Coalesce => {
                        join(vec![Branch::Value(left.without_nullish()), right])
                    }
                    // A store is always truthy, so `store && value` is `value`.
                    LogicalOperator::And if left.is_store(true) => join(vec![right]),
                    LogicalOperator::And => join(vec![Branch::Value(Type::Unknown), right]),
                }
            }
            Expression::AssignmentExpression(assignment) if assignment.operator.is_assign() => {
                self.expression(&assignment.right)
            }
            Expression::SequenceExpression(sequence) => sequence
                .expressions
                .last()
                .map_or(Type::Unknown, |last| self.expression(last)),
            // Awaiting a store gives the store. We don't model promises.
            Expression::AwaitExpression(inner) => match self.expression(&inner.argument) {
                Type::Store => Type::Store,
                _ => Type::Unknown,
            },
            _ => Type::Unknown,
        }
    }

    fn branch(&self, value: &Expression<'_>) -> Branch {
        match value {
            Expression::StringLiteral(literal) if literal.value == "/" => Branch::RootPath,
            value => Branch::Value(self.expression(value)),
        }
    }

    /// The value of a call to `$state`, `$derived` or one of their variants.
    fn rune(&self, call: &CallExpression<'_>) -> Option<Type> {
        let (rune, method) = match &call.callee {
            Expression::Identifier(id) => (id, None),
            Expression::StaticMemberExpression(member) => match &member.object {
                Expression::Identifier(id) => (id, Some(member.property.name.as_str())),
                _ => return None,
            },
            _ => return None,
        };
        if !self.is_global(rune) {
            return None;
        }
        let takes_function = match (rune.name.as_str(), method) {
            ("$state", None | Some("raw")) | ("$derived", None) => false,
            ("$derived", Some("by")) => true,
            _ => return None,
        };
        let argument = call.arguments.first().and_then(Argument::as_expression);
        // `$state<T>(value)`, where leaving out the value adds `undefined`.
        if let Some(declared) = call.type_arguments.as_ref().and_then(|t| t.params.first()) {
            let declared = self.ts_type(declared);
            return Some(match argument {
                Some(_) => declared,
                None => Type::union(vec![declared, Type::Undefined]),
            });
        }
        Some(match argument {
            Some(function) if takes_function => self.expression(function).call(Some(0)),
            Some(value) => self.expression(value),
            None => Type::Undefined,
        })
    }

    /// Whether a `?.` in the chain may stop it and give `undefined`.
    fn may_short_circuit(&self, chain: &ChainExpression<'_>) -> bool {
        let step = |optional: bool, object: &Expression<'_>| {
            optional && self.expression(object).may_be_nullish()
        };
        let (mut stops, mut object) = match &chain.expression {
            ChainElement::CallExpression(call) => (step(call.optional, &call.callee), &call.callee),
            element => match element.as_member_expression() {
                Some(member) => (step(member.optional(), member.object()), member.object()),
                None => return true,
            },
        };
        while !stops {
            let (optional, inner) = match object {
                Expression::CallExpression(call) => (call.optional, &call.callee),
                object => match object.as_member_expression() {
                    Some(member) => (member.optional(), member.object()),
                    None => break,
                },
            };
            stops = step(optional, inner);
            object = inner;
        }
        stops
    }

    pub(super) fn member(&self, member: &MemberExpression<'_>) -> Type {
        let object = self.expression(member.object());
        match member.static_property_name() {
            Some(name) => self.property(&object, name.as_str().unwrap_or_default()),
            None => object.element(),
        }
    }

    fn property(&self, object: &Type, name: &str) -> Type {
        match object {
            Type::Object(members) => members
                .iter()
                .rev()
                .find(|(member, _)| member == name)
                .map_or(Type::Unknown, |(_, member)| member.clone()),
            Type::Intersection(types) => types
                .iter()
                .map(|t| self.property(t, name))
                .find(|t| !matches!(t, Type::Unknown))
                .unwrap_or(Type::Unknown),
            // Reading a member that some types don't have is a type error, so a check
            // like `if (!prompt.signedIn)` must have ruled those out.
            Type::Union(types) => Type::union(
                types
                    .iter()
                    .filter(|t| !t.is_nullish() && !t.lacks(name))
                    .map(|t| self.property(t, name))
                    .collect(),
            ),
            Type::Module(module) => self.export(&module.source, module.importer.as_deref(), name),
            _ => Type::Unknown,
        }
    }

    pub(super) fn identifier(&self, id: &IdentifierReference<'_>) -> Type {
        let Some(reference) = id
            .reference_id
            .get()
            .map(|reference| self.semantic.scoping().get_reference(reference))
        else {
            return Type::Unknown;
        };
        let Some(symbol) = reference.symbol_id() else {
            return match id.name.as_str() {
                "undefined" => Type::Undefined,
                _ => Type::Unknown,
            };
        };
        let declared = self.symbol(symbol);
        if self.is_checked_truthy(reference.node_id(), symbol) {
            declared.without_nullish()
        } else {
            declared
        }
    }

    /// Whether `node` only runs after a check like `if (symbol)`.
    fn is_checked_truthy(&self, node: NodeId, symbol: SymbolId) -> bool {
        let nodes = self.semantic.nodes();
        let is_reassigned = self.semantic.scoping().symbol_is_mutated(symbol);
        let span = nodes.kind(node).span();
        for ancestor in nodes.ancestor_kinds(node) {
            let (test, checked) = match ancestor {
                AstKind::IfStatement(statement) => (&statement.test, statement.consequent.span()),
                AstKind::ConditionalExpression(conditional) => {
                    (&conditional.test, conditional.consequent.span())
                }
                AstKind::LogicalExpression(logical) if logical.operator == LogicalOperator::And => {
                    (&logical.left, logical.right.span())
                }
                // The variable may have changed by the time a callback runs.
                AstKind::Function(_) | AstKind::ArrowFunctionExpression(_) if is_reassigned => {
                    return false;
                }
                _ => continue,
            };
            if checked.contains_inclusive(span) && self.implies_truthy(test, symbol) {
                return true;
            }
        }
        false
    }

    fn implies_truthy(&self, test: &Expression<'_>, symbol: SymbolId) -> bool {
        match test {
            Expression::Identifier(id) => id.reference_id.get().is_some_and(|reference| {
                self.semantic.scoping().get_reference(reference).symbol_id() == Some(symbol)
            }),
            Expression::LogicalExpression(logical) if logical.operator == LogicalOperator::And => {
                self.implies_truthy(&logical.left, symbol)
                    || self.implies_truthy(&logical.right, symbol)
            }
            Expression::BinaryExpression(binary)
                if binary.operator == BinaryOperator::Inequality
                    && binary.right.is_null_or_undefined() =>
            {
                self.implies_truthy(&binary.left, symbol)
            }
            _ => false,
        }
    }

    /// The type a variable is declared with, before any checks narrow it.
    pub(super) fn symbol(&self, symbol: SymbolId) -> Type {
        if let Some(known) = self.symbols.borrow().get(&symbol) {
            return known.clone();
        }
        self.symbols.borrow_mut().insert(symbol, Type::Unknown);
        let resolved = self.declared_type(symbol);
        self.symbols.borrow_mut().insert(symbol, resolved.clone());
        resolved
    }

    fn declared_type(&self, symbol: SymbolId) -> Type {
        let scoping = self.semantic.scoping();
        let nodes = self.semantic.nodes();
        if self
            .component
            .is_some_and(|component| component.is_reactive_variable(symbol))
        {
            return self.reactive_variable(symbol);
        }
        let name_span = scoping.symbol_span(symbol);
        let declaration = scoping.symbol_declaration(symbol);
        match nodes.kind(declaration) {
            AstKind::VariableDeclarator(declarator) => {
                let whole = self.declarator(declarator);
                self.pattern(&declarator.id, whole, name_span)
                    .unwrap_or(Type::Unknown)
            }
            AstKind::FormalParameter(param) => {
                let whole = if let Some(annotation) = &param.type_annotation {
                    self.ts_type(&annotation.type_annotation)
                } else if let Some(initializer) = &param.initializer {
                    self.expression(initializer)
                } else {
                    self.each_item(symbol)
                };
                let whole = if param.optional {
                    Type::union(vec![whole, Type::Undefined])
                } else {
                    whole
                };
                self.pattern(&param.pattern, whole, name_span)
                    .unwrap_or(Type::Unknown)
            }
            AstKind::Function(function) => self
                .overloads(symbol)
                .unwrap_or_else(|| self.function(function)),
            AstKind::TSTypeAliasDeclaration(alias) => self.ts_type(&alias.type_annotation),
            AstKind::TSInterfaceDeclaration(interface) => {
                let mut parts = vec![self.signatures(&interface.body.body)];
                parts.extend(
                    interface
                        .extends
                        .iter()
                        .map(|parent| self.type_name(&parent.type_name)),
                );
                Type::Intersection(Rc::new(parts))
            }
            AstKind::ImportSpecifier(_)
            | AstKind::ImportDefaultSpecifier(_)
            | AstKind::ImportNamespaceSpecifier(_) => self.import(declaration),
            _ => Type::Unknown,
        }
    }

    /// The signatures of `function f(): A; function f(b: B): C; function f(…) {…}`.
    fn overloads(&self, symbol: SymbolId) -> Option<Type> {
        let nodes = self.semantic.nodes();
        let signatures: Vec<_> = self
            .semantic
            .scoping()
            .symbol_declarations(symbol)
            .filter_map(|declaration| match nodes.kind(declaration) {
                AstKind::Function(function) if function.body.is_none() => {
                    Some(self.function(function))
                }
                _ => None,
            })
            .collect();
        (!signatures.is_empty()).then(|| Type::Intersection(Rc::new(signatures)))
    }

    fn declarator(&self, declarator: &VariableDeclarator<'_>) -> Type {
        if let Some(annotation) = &declarator.type_annotation {
            return self.ts_type(&annotation.type_annotation);
        }
        match declarator.init.as_ref().map(|init| self.expression(init)) {
            // `let store = null` takes its type from later assignments.
            Some(init) if !init.is_nullish() => init,
            _ => Type::Unknown,
        }
    }

    /// The type of the name at `name_span` when `pattern` is matched with `whole`.
    /// `None` if the pattern doesn't declare it.
    fn pattern(&self, pattern: &BindingPattern<'_>, whole: Type, name_span: Span) -> Option<Type> {
        match pattern {
            BindingPattern::BindingIdentifier(id) => (id.span == name_span).then_some(whole),
            BindingPattern::ObjectPattern(object) => {
                object.properties.iter().find_map(|property| {
                    let value = property.key.static_name().map_or(Type::Unknown, |name| {
                        self.property(&whole, name.as_str().unwrap_or_default())
                    });
                    self.pattern(&property.value, value, name_span)
                })
            }
            BindingPattern::ArrayPattern(array) => array
                .elements
                .iter()
                .filter_map(|element| element.as_binding_pattern())
                .find_map(|element| self.pattern(element, whole.element(), name_span)),
            BindingPattern::AssignmentPattern(pattern) => {
                // A default replaces `undefined`, but not `null`.
                let given = whole.without(|t| matches!(t, Type::Undefined));
                // It must fit the declared type, even when we can't tell.
                let value = if given.is_nullable_pathname() {
                    given
                } else {
                    Type::union(vec![given, self.expression(&pattern.right)])
                };
                self.pattern(&pattern.left, value, name_span)
            }
        }
    }

    /// The item type of the `{#each}` block that declares `symbol`.
    fn each_item(&self, symbol: SymbolId) -> Type {
        if let Some(each) = self.program.and_then(|p| p.each_binding(symbol)) {
            return self.expression(each.array).element();
        }
        let name_span = self.semantic.scoping().symbol_span(symbol);
        let item = self.component.and_then(|component| {
            let name = component.source_span(name_span)?;
            component
                .template_expressions()
                .find_map(|(slot, list)| match slot {
                    Slot::Each(block) if block.context_span.contains_inclusive(name) => {
                        Some(self.expression(list).element())
                    }
                    _ => None,
                })
        });
        item.unwrap_or(Type::Unknown)
    }

    /// The type of `name` in `$: name = value`.
    fn reactive_variable(&self, symbol: SymbolId) -> Type {
        let name = self.semantic.scoping().symbol_name(symbol);
        self.component
            .into_iter()
            .flat_map(ComponentModel::reactive_statements)
            .find_map(|statement| {
                let Statement::ExpressionStatement(body) = &statement.body else {
                    return None;
                };
                let Expression::AssignmentExpression(assignment) = &body.expression else {
                    return None;
                };
                match &assignment.left {
                    AssignmentTarget::AssignmentTargetIdentifier(id) if id.name == name => {
                        Some(self.expression(&assignment.right))
                    }
                    _ => None,
                }
            })
            .unwrap_or(Type::Unknown)
    }

    fn function(&self, function: &Function<'_>) -> Type {
        let return_type = function.return_type.as_deref();
        self.signature(&function.params, return_type, || match &function.body {
            Some(body) if !function.r#async && !function.generator => self.returned(body),
            _ => Type::Unknown,
        })
    }

    /// A function type. `returned` works out what the body returns, for functions
    /// without a return type.
    fn signature(
        &self,
        params: &FormalParameters<'_>,
        return_type: Option<&TSTypeAnnotation<'_>>,
        returned: impl FnOnce() -> Type,
    ) -> Type {
        let required = params
            .items
            .iter()
            .rposition(|param| !param.optional && param.initializer.is_none())
            .map_or(0, |last| last + 1);
        let most = if params.rest.is_some() {
            usize::MAX
        } else {
            params.items.len()
        };
        Type::Function(Rc::new(FunctionType {
            params: params
                .items
                .iter()
                .map(|param| match &param.type_annotation {
                    Some(annotation) => self.ts_type(&annotation.type_annotation),
                    None => Type::Unknown,
                })
                .collect(),
            arity: required..=most,
            returns: match return_type {
                Some(annotation) => self.ts_type(&annotation.type_annotation),
                None => returned(),
            },
        }))
    }

    /// Like [`Self::signature`], for functions without a body.
    fn declared_signature(
        &self,
        params: &FormalParameters<'_>,
        return_type: Option<&TSTypeAnnotation<'_>>,
    ) -> Type {
        self.signature(params, return_type, || Type::Unknown)
    }

    /// The type of everything a function body returns.
    fn returned(&self, body: &FunctionBody<'_>) -> Type {
        let mut returns = Returns {
            types: self,
            branches: Vec::new(),
        };
        returns.visit_function_body(body);
        if !always_exits(&body.statements) {
            returns.branches.push(Branch::Value(Type::Undefined));
        }
        join(returns.branches)
    }

    fn ts_type(&self, ty: &TSType<'_>) -> Type {
        match ty {
            TSType::TSAnyKeyword(_) | TSType::TSUnknownKeyword(_) => Type::Any,
            TSType::TSNullKeyword(_) => Type::Null,
            TSType::TSUndefinedKeyword(_) => Type::Undefined,
            TSType::TSParenthesizedType(inner) => self.ts_type(&inner.type_annotation),
            TSType::TSTypeOperatorType(inner) => self.ts_type(&inner.type_annotation),
            TSType::TSUnionType(union) => {
                Type::union(union.types.iter().map(|t| self.ts_type(t)).collect())
            }
            TSType::TSIntersectionType(intersection) => Type::Intersection(Rc::new(
                intersection.types.iter().map(|t| self.ts_type(t)).collect(),
            )),
            TSType::TSArrayType(array) => Type::Array(Rc::new(self.ts_type(&array.element_type))),
            TSType::TSFunctionType(function) => {
                self.declared_signature(&function.params, Some(&function.return_type))
            }
            TSType::TSTypeLiteral(literal) => self.signatures(&literal.members),
            // `import('module').Name`
            TSType::TSImportType(import) => match &import.qualifier {
                Some(TSImportTypeQualifier::Identifier(name)) => self.export(
                    module_path(&import.source),
                    self.path.as_deref(),
                    &name.name,
                ),
                _ => Type::Unknown,
            },
            TSType::TSTypeQuery(query) => query
                .expr_name
                .as_ts_type_name()
                .map_or(Type::Unknown, |name| self.type_name(name)),
            TSType::TSIndexedAccessType(access) => {
                let object = self.ts_type(&access.object_type);
                match &access.index_type {
                    TSType::TSLiteralType(literal) => match &literal.literal {
                        TSLiteral::StringLiteral(name) => {
                            self.property(&object, name.value.as_str().unwrap_or_default())
                        }
                        _ => Type::Unknown,
                    },
                    TSType::TSNumberKeyword(_) => object.element(),
                    _ => Type::Unknown,
                }
            }
            TSType::TSTypeReference(reference) => {
                let argument = || {
                    reference
                        .type_arguments
                        .as_ref()
                        .and_then(|arguments| arguments.params.first())
                        .map_or(Type::Unknown, |argument| self.ts_type(argument))
                };
                match &reference.type_name {
                    TSTypeName::IdentifierReference(id) if self.is_global(id) => {
                        match id.name.as_str() {
                            "Array" | "ReadonlyArray" => Type::Array(Rc::new(argument())),
                            "NonNullable" => argument().without_nullish(),
                            "Readonly" => argument(),
                            _ => Type::Unknown,
                        }
                    }
                    name => self.type_name(name),
                }
            }
            _ => Type::Unknown,
        }
    }

    fn is_global(&self, id: &IdentifierReference<'_>) -> bool {
        let scoping = self.semantic.scoping();
        id.reference_id
            .get()
            .is_none_or(|reference| scoping.get_reference(reference).symbol_id().is_none())
    }

    fn type_name(&self, name: &TSTypeName<'_>) -> Type {
        match name {
            TSTypeName::IdentifierReference(id) => self.identifier(id),
            TSTypeName::QualifiedName(qualified) => {
                self.property(&self.type_name(&qualified.left), &qualified.right.name)
            }
            TSTypeName::ThisExpression(_) => Type::Unknown,
        }
    }

    /// The type of an interface body or object type.
    fn signatures(&self, signatures: &[TSSignature<'_>]) -> Type {
        let mut members = Vec::new();
        let mut call = None;
        let mut is_open = false;
        for signature in signatures {
            let (key, optional, member) = match signature {
                TSSignature::TSPropertySignature(property) => {
                    let member = property
                        .type_annotation
                        .as_ref()
                        .map_or(Type::Unknown, |annotation| {
                            self.ts_type(&annotation.type_annotation)
                        });
                    (&property.key, property.optional, member)
                }
                TSSignature::TSMethodSignature(method)
                    if method.kind != TSMethodSignatureKind::Set =>
                {
                    let function =
                        self.declared_signature(&method.params, method.return_type.as_deref());
                    let member = match method.kind {
                        TSMethodSignatureKind::Get => function.call(Some(0)),
                        _ => function,
                    };
                    (&method.key, method.optional, member)
                }
                TSSignature::TSCallSignatureDeclaration(signature) => {
                    let return_type = signature.return_type.as_deref();
                    call = Some(self.declared_signature(&signature.params, return_type));
                    continue;
                }
                TSSignature::TSMethodSignature(_) | TSSignature::TSIndexSignature(_) => {
                    is_open = true;
                    continue;
                }
                _ => continue,
            };
            let Some(name) = key.static_name() else {
                continue;
            };
            let member = if optional {
                Type::union(vec![member, Type::Undefined])
            } else {
                member
            };
            members.push((name.display().to_string(), member));
        }
        let object = object_type(members, is_open);
        match call {
            Some(call) => Type::Intersection(Rc::new(vec![object, call])),
            None => object,
        }
    }

    fn is_get_context(&self, callee: &Expression<'_>) -> bool {
        let Expression::Identifier(id) = callee else {
            return false;
        };
        let scoping = self.semantic.scoping();
        id.reference_id
            .get()
            .and_then(|reference| scoping.get_reference(reference).symbol_id())
            .is_some_and(|symbol| {
                let declaration = scoping.symbol_declaration(symbol);
                let nodes = self.semantic.nodes();
                matches!(
                    (nodes.kind(declaration), nodes.parent_kind(declaration)),
                    (AstKind::ImportSpecifier(specifier), AstKind::ImportDeclaration(import))
                        if specifier.imported.name() == "getContext"
                            && import.source.value == "svelte"
                )
            })
    }

    fn import(&self, specifier: NodeId) -> Type {
        let nodes = self.semantic.nodes();
        let AstKind::ImportDeclaration(import) = nodes.parent_kind(specifier) else {
            return Type::Unknown;
        };
        let source = module_path(&import.source);
        let importer = self.path.as_deref();
        match nodes.kind(specifier) {
            AstKind::ImportSpecifier(specifier) => {
                self.export(source, importer, &specifier.imported.name())
            }
            AstKind::ImportDefaultSpecifier(_) => self.export(source, importer, "default"),
            AstKind::ImportNamespaceSpecifier(_) => module_type(source, importer),
            _ => Type::Unknown,
        }
    }

    /// The type of the export `name` of the module `source`, imported by `importer`.
    fn export(&self, source: &str, importer: Option<&Path>, name: &str) -> Type {
        if let Some(known) = library_export(source, name) {
            return known;
        }
        if self.file_depth >= MAX_FILE_DEPTH {
            return Type::Unknown;
        }
        let Some((path, content)) = importer.and_then(|importer| read_module(source, importer))
        else {
            return Type::Unknown;
        };
        let key = (path.clone(), name.to_string());
        if let Some(known) = self.exports.borrow().get(&key) {
            return known.clone();
        }
        self.exports.borrow_mut().insert(key.clone(), Type::Unknown);

        let allocator = Allocator::default();
        let source_type = SourceType::from_path(&path).unwrap_or_else(|_| SourceType::ts());
        let parsed = Parser::new(&allocator, &content, source_type).parse();
        let semantic = crate::linter::semantic_builder()
            .build(&parsed.program)
            .semantic;
        let resolver = TypeResolver {
            semantic: &semantic,
            component: None,
            program: None,
            path: Some(path),
            file_depth: self.file_depth + 1,
            symbols: RefCell::default(),
            exports: Rc::clone(&self.exports),
        };
        let resolved = resolver.own_export(name);
        self.exports.borrow_mut().insert(key, resolved.clone());
        resolved
    }

    /// The type of something this file exports.
    fn own_export(&self, name: &str) -> Type {
        let importer = self.path.as_deref();
        for statement in &self.semantic.nodes().program().body {
            let found = match statement {
                Statement::ExportDeclaration(export) => {
                    self.exported_declaration(&export.declaration, name)
                }
                Statement::ExportNamedDeclaration(export) => {
                    exported_local(&export.specifiers, name)
                        .and_then(|local| self.root_symbol(local))
                }
                Statement::ExportFromDeclaration(export) => {
                    exported_local(&export.specifiers, name)
                        .map(|local| self.export(module_path(&export.source), importer, local))
                }
                Statement::ExportDefaultDeclaration(export) if name == "default" => export
                    .declaration
                    .as_expression()
                    .map(|value| self.expression(value)),
                Statement::ExportAllDeclaration(export) => match &export.exported {
                    Some(exported) if exported.name() == name => {
                        Some(module_type(module_path(&export.source), importer))
                    }
                    Some(_) => None,
                    None => Some(self.export(module_path(&export.source), importer, name))
                        .filter(|found| !matches!(found, Type::Unknown)),
                },
                _ => None,
            };
            if let Some(found) = found {
                return found;
            }
        }
        Type::Unknown
    }

    fn exported_declaration(&self, declaration: &Declaration<'_>, name: &str) -> Option<Type> {
        let declares = match declaration {
            Declaration::VariableDeclaration(declaration) => declaration
                .declarations
                .iter()
                .flat_map(|declarator| declarator.id.get_binding_identifiers())
                .any(|id| id.name == name),
            declaration => declaration.id().is_some_and(|id| id.name == name),
        };
        declares.then(|| self.root_symbol(name)).flatten()
    }

    fn root_symbol(&self, name: &str) -> Option<Type> {
        self.semantic
            .scoping()
            .get_root_binding(name.into())
            .map(|symbol| self.symbol(symbol))
    }
}

/// One of the values an expression or function can give.
enum Branch {
    Value(Type),
    /// The literal `'/'`.
    RootPath,
}

/// The type of an expression with these branches. TypeScript drops `'/'` next to a
/// `ResolvedPathname`, which covers it. Other literals are only covered when such a
/// route exists, which we don't know.
fn join(branches: Vec<Branch>) -> Type {
    let mut has_root_path = false;
    let mut values = Vec::with_capacity(branches.len());
    for branch in branches {
        match branch {
            Branch::Value(value) => values.push(value),
            Branch::RootPath => has_root_path = true,
        }
    }
    let joined = Type::union(values);
    if has_root_path && !joined.is_nullable_pathname() {
        return Type::union(vec![joined, Type::Unknown]);
    }
    joined
}

/// Collects what a function returns, not what functions inside it return.
struct Returns<'r, 'c, 'a> {
    types: &'r TypeResolver<'c, 'a>,
    branches: Vec<Branch>,
}

impl<'b> Visit<'b> for Returns<'_, '_, '_> {
    fn visit_return_statement(&mut self, statement: &ReturnStatement<'b>) {
        self.branches.push(match &statement.argument {
            Some(value) => self.types.branch(value),
            None => Branch::Value(Type::Undefined),
        });
    }

    fn visit_function(&mut self, _: &Function<'b>, _: ScopeFlags) {}

    fn visit_arrow_function_expression(&mut self, _: &ArrowFunctionExpression<'b>) {}
}

/// Whether the end of these statements can't be reached. When unsure, it can.
fn always_exits(statements: &[Statement<'_>]) -> bool {
    statements.iter().any(|statement| match statement {
        Statement::ReturnStatement(_) | Statement::ThrowStatement(_) => true,
        Statement::BlockStatement(block) => always_exits(&block.body),
        Statement::IfStatement(branches) => branches.alternate.as_ref().is_some_and(|alternate| {
            always_exits(std::slice::from_ref(&branches.consequent))
                && always_exits(std::slice::from_ref(alternate))
        }),
        Statement::TryStatement(attempt) => {
            let finalizer_exits = attempt
                .finalizer
                .as_ref()
                .is_some_and(|finalizer| always_exits(&finalizer.body));
            let handler_exits = attempt
                .handler
                .as_ref()
                .is_none_or(|handler| always_exits(&handler.body.body));
            finalizer_exits || (handler_exits && always_exits(&attempt.block.body))
        }
        // Cases fall through to the last one, unless something breaks out.
        Statement::SwitchStatement(switch) => {
            let mut breaks = HasBreak(false);
            breaks.visit_switch_statement(switch);
            !breaks.0
                && switch.cases.iter().any(|case| case.test.is_none())
                && switch
                    .cases
                    .last()
                    .is_some_and(|case| always_exits(&case.consequent))
        }
        _ => false,
    })
}

/// Finds a `break`, also one that only leaves a loop.
struct HasBreak(bool);

impl<'b> Visit<'b> for HasBreak {
    fn visit_break_statement(&mut self, _: &BreakStatement<'b>) {
        self.0 = true;
    }

    fn visit_function(&mut self, _: &Function<'b>, _: ScopeFlags) {}

    fn visit_arrow_function_expression(&mut self, _: &ArrowFunctionExpression<'b>) {}
}

/// How many arguments a call has. `None` when a spread hides that.
fn argument_count(call: &CallExpression<'_>) -> Option<usize> {
    let has_spread = call.arguments.iter().any(Argument::is_spread);
    (!has_spread).then_some(call.arguments.len())
}

/// An object type. `is_open` when it may have more members than these.
fn object_type(members: Vec<(String, Type)>, is_open: bool) -> Type {
    let object = Type::Object(Rc::new(members));
    if is_open {
        Type::Intersection(Rc::new(vec![object, Type::Unknown]))
    } else {
        object
    }
}

/// The local name of what `export { local as name }` exports.
fn exported_local<'a>(specifiers: &[ExportSpecifier<'a>], name: &str) -> Option<&'a str> {
    specifiers
        .iter()
        .find(|specifier| specifier.exported.name() == name)
        .map(|specifier| specifier.local.name().as_str())
}

/// The path of an import. Paths that aren't valid Unicode lead nowhere.
fn module_path<'a>(source: &StringLiteral<'a>) -> &'a str {
    source.value.as_str().unwrap_or_default()
}

fn module_type(source: &str, importer: Option<&Path>) -> Type {
    Type::Module(Rc::new(ModuleRef {
        source: source.to_string(),
        importer: importer.map(Path::to_path_buf),
    }))
}

/// Exports of well-known packages, which we don't read from `node_modules`.
fn library_export(source: &str, name: &str) -> Option<Type> {
    let function = Type::any_function;
    match (source, name) {
        ("$app/types", "ResolvedPathname") => Some(Type::ResolvedPathname),
        ("$app/paths", "resolve") => Some(function(Type::ResolvedPathname)),
        ("svelte/store", "writable" | "readable" | "derived" | "readonly" | "toStore")
        | ("svelte/motion", "tweened" | "spring") => Some(function(Type::Store)),
        ("svelte/store", "Writable" | "Readable")
        | ("svelte/motion", "Tweened")
        | ("$app/stores", "page" | "navigating" | "updated")
        | (
            "svelte-i18n",
            "_" | "t" | "format" | "date" | "number" | "time" | "json" | "locale" | "locales"
            | "dictionary" | "isLoading",
        ) => Some(Type::Store),
        ("svelte/store", "Subscriber" | "Unsubscriber" | "Updater" | "StartStopNotifier")
        | ("svelte/action", "Action") => Some(function(Type::Unknown)),
        _ => None,
    }
}

/// Where a relative path, a `$lib` path, or a `#` path from the `imports` of
/// `package.json` points to. The file extension may be missing.
pub(super) fn local_import(source: &str, importer: &Path) -> Option<PathBuf> {
    if source.starts_with('.') {
        return Some(importer.parent()?.join(source));
    }
    if source.starts_with('#') {
        return package_import(source, importer);
    }
    let rest = source.strip_prefix("$lib")?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    let lib = std::path::absolute(importer)
        .ok()?
        .ancestors()
        .map(|directory| directory.join("src/lib"))
        .find(|lib| lib.is_dir())?;
    Some(lib.join(rest.trim_start_matches('/')))
}

/// Find and read a module that [`local_import`] can locate.
fn read_module(source: &str, importer: &Path) -> Option<(PathBuf, String)> {
    let base = local_import(source, importer)?;
    let base = base.to_str()?;
    // TypeScript allows importing `./store.ts` as `./store.js`.
    let stem = base.strip_suffix(".js").unwrap_or(base);
    [
        format!("{stem}.ts"),
        format!("{stem}.d.ts"),
        base.to_string(),
        format!("{base}.js"),
        format!("{base}/index.ts"),
        format!("{base}/index.js"),
    ]
    .into_iter()
    .filter(|path| path.ends_with(".ts") || path.ends_with(".js"))
    .find_map(|path| {
        let content = std::fs::read_to_string(&path).ok()?;
        Some((PathBuf::from(path), content))
    })
}

/// The file that `imports` in the nearest `package.json` gives for `source`.
fn package_import(source: &str, importer: &Path) -> Option<PathBuf> {
    let importer = std::path::absolute(importer).ok()?;
    let root = ancestors_with(&importer, "package.json").next()?;
    let manifest = read_json(&root.join("package.json"))?;
    let path = import_path(manifest["imports"].as_object()?, source)?;
    Some(root.join(path))
}

/// Look up `source` like Node does: an exact match first, then the most specific
/// pattern, like `"#lib/*": "./src/lib/*"`.
/// <https://nodejs.org/api/esm.html#resolution-algorithm-specification>
fn import_path(
    imports: &serde_json::Map<String, serde_json::Value>,
    source: &str,
) -> Option<String> {
    if let Some(target) = imports.get(source) {
        return import_target(target).map(str::to_string);
    }
    let (_, target, matched) = imports
        .iter()
        .filter_map(|(pattern, target)| {
            let (start, end) = pattern.split_once('*')?;
            let matched = source.strip_prefix(start)?.strip_suffix(end)?;
            (!matched.is_empty()).then_some(((start.len(), pattern.len()), target, matched))
        })
        .max_by_key(|(specificity, ..)| *specificity)?;
    Some(import_target(target)?.replace('*', matched))
}

/// Conditions that lead to source code or types, best first. We don't follow the order
/// in `package.json`, because `serde_json` sorts keys.
const IMPORT_CONDITIONS: [&str; 4] = ["types", "svelte", "import", "default"];

/// The path in a target, relative to the package. A target is a path, a list of
/// targets, or an object of targets by condition. Other packages lead nowhere.
fn import_target(target: &serde_json::Value) -> Option<&str> {
    match target {
        serde_json::Value::String(path) => path.strip_prefix("./"),
        serde_json::Value::Array(targets) => targets.iter().find_map(import_target),
        serde_json::Value::Object(targets) => IMPORT_CONDITIONS
            .iter()
            .filter_map(|condition| targets.get(*condition))
            .find_map(import_target),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn path(imports: &serde_json::Value, source: &str) -> Option<String> {
        import_path(imports.as_object().unwrap(), source)
    }

    #[test]
    fn imports_use_the_most_specific_pattern() {
        let imports = json!({
            "#lib": "./src/lib/index.js",
            "#lib/*": "./src/lib/*",
            "#lib/*.js": "./src/js/*.ts",
            "#lib/server/*": "./src/server/*/*.js",
            "#lib/private/*": null,
        });
        let expected = [
            ("#lib", Some("src/lib/index.js")),
            ("#lib/a/b", Some("src/lib/a/b")),
            ("#lib/a.js", Some("src/js/a.ts")),
            ("#lib/server/db", Some("src/server/db/db.js")),
            ("#lib/private/key", None),
            ("#lib/", None),
            ("#other", None),
        ];
        for (source, target) in expected {
            assert_eq!(path(&imports, source).as_deref(), target, "{source}");
        }
    }

    #[test]
    fn import_targets_may_be_lists_and_conditions() {
        let imports = json!({
            "#a": { "browser": "./b.js", "default": "./d.js", "types": "./t.d.ts" },
            "#b": { "import": { "default": "./nested.js" } },
            "#c": ["some-package", "./fallback.js"],
            "#d": "some-package",
        });
        assert_eq!(path(&imports, "#a").as_deref(), Some("t.d.ts"));
        assert_eq!(path(&imports, "#b").as_deref(), Some("nested.js"));
        assert_eq!(path(&imports, "#c").as_deref(), Some("fallback.js"));
        assert_eq!(path(&imports, "#d"), None);
    }

    #[test]
    fn unions_stay_flat_and_distinct() {
        let mut ty = Type::union(vec![Type::Store, Type::Null]);
        for _ in 0..100 {
            ty = Type::union(vec![ty.clone(), ty]);
        }
        assert!(matches!(&ty, Type::Union(types) if types.len() == 2));
        assert!(matches!(ty.without_nullish(), Type::Store));
    }
}
