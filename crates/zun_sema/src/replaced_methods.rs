//! Methods a program replaces by assignment (`s.write = fn`,
//! `S.prototype.connect = fn`, `Object.defineProperty(S.prototype, "m", ...)`).
//!
//! A typed call goes through the vtable, which an assignment does not change.
//! The names of the program's own methods (and of the `Map` / `Set` methods its
//! subclasses inherit) that appear as the target of one are collected here, and every access to them is then resolved by name at run
//! time. Only the name is compared: telling which object is assigned to needs
//! the types, and a call resolved by name is never wrong, only slower.

use super::Checker;
use std::collections::HashSet;
use zun_syntax::ast;

impl Checker<'_> {
    pub(super) fn collect_replaced_methods(&mut self, program: &ast::Program) {
        // A program class that extends `Map` or `Set` inherits the methods of
        // the prelude base, so those are replaceable too.
        let mut bases: HashSet<usize> = HashSet::new();
        for (index, class) in program.classes.iter().enumerate() {
            if class.span.start >= self.prelude_start {
                continue;
            }
            let mut walk = self.classes[index].base;
            // Bounded: a cyclic `extends` chain is diagnosed elsewhere.
            for _ in 0..program.classes.len() {
                let Some(current) = walk.map(|base| base as usize) else {
                    break;
                };
                let name = self.text(&program.classes[current].name);
                if matches!(name, "__BuiltinMap" | "__BuiltinSet") {
                    bases.insert(current);
                    break;
                }
                walk = self.classes[current].base;
            }
        }
        let methods: HashSet<&str> = program
            .classes
            .iter()
            .enumerate()
            .filter(|(index, class)| {
                class.span.start < self.prelude_start || bases.contains(index)
            })
            .flat_map(|(_, class)| &class.methods)
            .filter(|method| !method.is_static && method.accessor.is_none())
            .map(|method| self.text(&method.name))
            .filter(|name| *name != "constructor" && !name.starts_with('#'))
            .collect();
        if methods.is_empty() {
            return;
        }
        // A name some class also declares as a field is assigned as a field.
        let fields: HashSet<&str> = program
            .classes
            .iter()
            .filter(|class| class.span.start < self.prelude_start)
            .flat_map(|class| &class.fields)
            .map(|field| self.text(&field.name))
            .collect();
        let own = &self.source[..self.source.len().min(self.prelude_start as usize)];
        let mut found: HashSet<String> = assigned_members(own)
            .filter(|name| methods.contains(name) && !fields.contains(name))
            .map(str::to_string)
            .collect();
        found.extend(self.shadowed_methods(program));
        // §20.1.2.4: `defineProperty(C.prototype, key, ..)` with a key only
        // known at run time may replace any method of `C`'s chain.
        for class in computed_definitions(own) {
            let Some(index) = program
                .classes
                .iter()
                .position(|c| c.span.start < self.prelude_start && self.text(&c.name) == class)
            else {
                continue;
            };
            let mut walk = Some(index);
            // Bounded, as above.
            for _ in 0..=program.classes.len() {
                let Some(current) = walk else {
                    break;
                };
                found.extend(
                    program.classes[current]
                        .methods
                        .iter()
                        .map(|method| self.text(&method.name))
                        .filter(|name| methods.contains(name) && !fields.contains(name))
                        .map(str::to_string),
                );
                walk = self.classes[current].base.map(|base| base as usize);
            }
        }
        self.replaced_methods = found;
    }

    /// Names of *static* methods a program assigns over
    /// (`(JSON as any).stringify = wrapper`).
    ///
    /// A `Class.staticMethod(...)` call lowers to a direct `StaticCall` with no
    /// property lookup, so an assignment over the static was invisible to it:
    /// §13.3.6.1 evaluates the member expression first, and §25.5 makes
    /// `JSON.stringify` writable. These names resolve by name instead, which is
    /// never wrong, only slower.
    ///
    /// Collected separately from `collect_replaced_methods`, which returns
    /// early when the program declares no instance methods of its own — a
    /// program that only wraps `JSON.stringify` declares none.
    pub(super) fn collect_replaced_statics(&mut self, program: &ast::Program) {
        let own = &self.source[..self.source.len().min(self.prelude_start as usize)];
        let assigned: HashSet<&str> = assigned_members(own).collect();
        if assigned.is_empty() {
            return;
        }
        // Every class, prelude included: `JSON`, `Math` and friends are prelude
        // classes of statics.
        self.replaced_statics = program
            .classes
            .iter()
            .flat_map(|class| &class.methods)
            .filter(|method| method.is_static && method.accessor.is_none())
            .map(|method| self.text(&method.name))
            .filter(|name| assigned.contains(name) && !name.starts_with('#'))
            .map(str::to_string)
            .collect();
    }

    /// Names a program class chain declares both as an instance field and as a
    /// method. The field is an own property and shadows the method, which the
    /// vtable cannot say, so these resolve by name too — also through a
    /// receiver typed as the base that only knows the method.
    fn shadowed_methods(&self, program: &ast::Program) -> HashSet<String> {
        let mut shadowed = HashSet::new();
        for (index, class) in program.classes.iter().enumerate() {
            if class.span.start >= self.prelude_start {
                continue;
            }
            let mut chain = vec![index];
            let mut walk = self.classes[index].base;
            // Bounded, as above.
            for _ in 0..program.classes.len() {
                let Some(current) = walk.map(|base| base as usize) else {
                    break;
                };
                chain.push(current);
                walk = self.classes[current].base;
            }
            // A prelude field is an implementation detail, not a JS property.
            let fields = chain
                .iter()
                .map(|&at| &program.classes[at])
                .filter(|class| class.span.start < self.prelude_start)
                .flat_map(|class| &class.fields)
                .filter(|field| !field.is_static);
            for field in fields {
                let name = self.text(&field.name);
                let is_method = chain
                    .iter()
                    .flat_map(|&at| &program.classes[at].methods)
                    .any(|method| {
                        !method.is_static
                            && method.accessor.is_none()
                            && self.text(&method.name) == name
                    });
                if is_method && name != "constructor" && !name.starts_with('#') {
                    shadowed.insert(name.to_string());
                }
            }
        }
        shadowed
    }

    /// Whether `name` on an instance of `class` is a method the program
    /// replaces somewhere.
    pub(super) fn is_replaced_method(&self, class: u32, name: &str) -> bool {
        self.replaced_methods.contains(name) && self.method_of(class, name).is_some()
    }
}

/// The names `source` assigns as members: `.name =`, `["name"] =`, and the key
/// of a `defineProperty` call.
fn assigned_members(source: &str) -> impl Iterator<Item = &str> {
    let dotted = source.match_indices('.').filter_map(|(at, _)| {
        let rest = &source[at + 1..];
        let length = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))?;
        is_assignment(&rest[length..]).then_some(&rest[..length])
    });
    let bracketed = source.match_indices('[').filter_map(|(at, _)| {
        let (name, rest) = quoted(&source[at + 1..])?;
        is_assignment(rest.trim_start().strip_prefix(']')?).then_some(name)
    });
    let defined = source.match_indices("defineProperty(").filter_map(|(at, call)| {
        let rest = &source[at + call.len()..];
        let comma = rest.find(',')?;
        quoted(rest[comma + 1..].trim_start()).map(|(name, _)| name)
    });
    dotted.chain(bracketed).chain(defined).filter(|name| !name.is_empty())
}

/// The `X` of every `defineProperty(X.prototype, key, ..)` in `source` whose
/// `key` is not a string literal.
fn computed_definitions(source: &str) -> impl Iterator<Item = &str> {
    source.match_indices("defineProperty(").filter_map(|(at, call)| {
        let (target, rest) = source[at + call.len()..].split_once(',')?;
        let class = target.trim().strip_suffix(".prototype")?;
        quoted(rest.trim_start()).is_none().then_some(class)
    })
}

/// Whether `rest`, what follows a member, assigns to it.
fn is_assignment(rest: &str) -> bool {
    rest.trim_start()
        .strip_prefix('=')
        .is_some_and(|after| !after.starts_with(['=', '>']))
}

/// The contents of the string literal `text` starts with, and what follows it.
fn quoted(text: &str) -> Option<(&str, &str)> {
    let quote = text.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let end = text[1..].find(quote)?;
    Some((&text[1..1 + end], &text[end + 2..]))
}
