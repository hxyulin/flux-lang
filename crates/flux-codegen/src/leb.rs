//! The sizes in exception tables, worked out before assembly.
//!
//! keel writes a function's exception table with LEB128 fields that are
//! differences of labels, such as the distance from the start of the
//! function to a call. The width of such a field depends on its value, so
//! keel's assembler assembles the whole object again until no field gets
//! wider, usually several times. But the labels of one table and its
//! function are in one chunk, where the size of every item is known.
//! [`resolve`] applies the assembler's rule to the chunk alone and leaves it
//! constants, which need a single pass and give the same bytes.

use keel_asm_ir::{Directive, Expression, Item, Program};
use rustc_hash::FxHashMap;

/// What an item of a chunk does to the positions after it.
enum Step {
    /// Takes this many bytes.
    Bytes(u64),
    /// Continues at the next multiple of two to this power.
    Align(u8),
    /// Continues at a place whose distance from here is not known.
    Elsewhere,
    Label(usize),
    /// The field with this index.
    Field(usize),
}

/// A label's place: the stretch of known sizes it is in, and the offset
/// there.
type Place = (u32, u64);

/// A field that is the difference of two labels, by index.
struct Field {
    item: usize,
    add: usize,
    subtract: usize,
    constant: i128,
}

/// Replaces the LEB128 label differences in an AArch64 chunk by their
/// values, if the chunk alone decides them all.
pub(crate) fn resolve(program: &mut Program) {
    let Some((steps, fields, labels)) = steps(&program.items) else {
        return;
    };
    let Some(values) = values(&steps, &fields, labels) else {
        return;
    };
    for (field, value) in fields.iter().zip(values) {
        let Item::Directive(Directive::Leb { expression, .. }) = &mut program.items[field.item]
        else {
            unreachable!("a field is a LEB128 directive");
        };
        *expression = Expression::constant(value.into());
    }
}

/// The steps and fields of a chunk and how many labels the fields name.
/// `None` if it has no field, or one that only the assembler can handle.
fn steps(items: &[Item]) -> Option<(Vec<Step>, Vec<Field>, usize)> {
    let mut names = FxHashMap::default();
    let mut fields = Vec::new();
    for (item, directive) in items.iter().enumerate() {
        let Item::Directive(Directive::Leb { signed, expression }) = directive else {
            continue;
        };
        let Some(add) = &expression.add else {
            continue;
        };
        let subtract = expression.subtract.as_ref().filter(|_| !signed)?;
        let mut name = |name| {
            let next = names.len();
            *names.entry(name).or_insert(next)
        };
        fields.push(Field {
            item,
            add: name(add.as_str()),
            subtract: name(subtract.as_str()),
            constant: expression.constant,
        });
    }
    if fields.is_empty() {
        return None;
    }
    let mut steps = Vec::new();
    let mut field = 0;
    for item in items {
        let size = match item {
            Item::Instruction(_) | Item::Symbolic(_) | Item::Branch { .. } => 4,
            Item::Label(name) => {
                if let Some(&label) = names.get(name.as_str()) {
                    steps.push(Step::Label(label));
                }
                continue;
            }
            Item::Directive(directive) => match directive {
                Directive::Bytes(bytes) => bytes.len() as u64,
                Directive::CString(bytes) => bytes.len() as u64 + 1,
                Directive::Integer { width, .. } => (*width).into(),
                Directive::Space(size) => *size,
                Directive::Leb { signed, expression } => {
                    if expression.add.is_some() {
                        steps.push(Step::Field(field));
                        field += 1;
                        continue;
                    }
                    match u64::try_from(expression.constant) {
                        Ok(value) if !signed => width(value),
                        _ => {
                            steps.push(Step::Elsewhere);
                            continue;
                        }
                    }
                }
                Directive::Align(power) => {
                    steps.push(Step::Align(*power));
                    continue;
                }
                Directive::Cfi(_)
                | Directive::File { .. }
                | Directive::Global(_)
                | Directive::Loc { .. }
                | Directive::NoDeadStrip(_)
                | Directive::PrivateExtern(_)
                | Directive::SubsectionsViaSymbols
                | Directive::WeakDefinition(_)
                | Directive::WeakReference(_) => continue,
                _ => {
                    steps.push(Step::Elsewhere);
                    continue;
                }
            },
            // The size of assembly text is the assembler's to find.
            _ => {
                steps.push(Step::Elsewhere);
                continue;
            }
        };
        match steps.last_mut() {
            Some(Step::Bytes(bytes)) => *bytes += size,
            _ => steps.push(Step::Bytes(size)),
        }
    }
    Some((steps, fields, names.len()))
}

/// The value of each field. As in keel's assembler, every field starts one
/// byte wide and widens while its value does not fit.
fn values(steps: &[Step], fields: &[Field], labels: usize) -> Option<Vec<u64>> {
    let mut widths = vec![1; fields.len()];
    let mut places = vec![None; labels];
    loop {
        place(steps, &widths, &mut places);
        let values: Vec<u64> = (fields.iter())
            .map(|field| {
                let (add, subtract): (Place, Place) = (places[field.add]?, places[field.subtract]?);
                let value = i128::from(add.1) - i128::from(subtract.1) + field.constant;
                (add.0 == subtract.0)
                    .then(|| u64::try_from(value).ok())
                    .flatten()
            })
            .collect::<Option<_>>()?;
        let mut settled = true;
        for (known, &value) in widths.iter_mut().zip(&values) {
            let needed = width(value);
            settled &= *known == needed;
            if *known > needed {
                // The assembler pads such a field, which a constant cannot.
                return None;
            }
            *known = needed;
        }
        if settled {
            return Some(values);
        }
    }
}

/// Finds where the labels are with fields of these widths.
fn place(steps: &[Step], widths: &[u64], places: &mut [Option<Place>]) {
    let (mut stretch, mut offset) = (0, 0u64);
    // The start of the stretch is a multiple of this.
    let mut aligned = 1;
    for step in steps {
        match *step {
            Step::Bytes(bytes) => offset += bytes,
            Step::Field(field) => offset += widths[field],
            Step::Label(label) => places[label] = Some((stretch, offset)),
            Step::Align(power) => {
                let alignment = 1u64 << power;
                if alignment <= aligned {
                    offset = offset.next_multiple_of(alignment);
                } else {
                    (stretch, offset, aligned) = (stretch + 1, 0, alignment);
                }
            }
            Step::Elsewhere => (stretch, offset, aligned) = (stretch + 1, 0, 1),
        }
    }
}

/// How many bytes `value` takes as an unsigned LEB128 number.
fn width(value: u64) -> u64 {
    u64::from((64 - (value | 1).leading_zeros()).div_ceil(7))
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_asm_ir::SectionKind;

    fn leb(add: &str, subtract: &str) -> Item {
        Item::Directive(Directive::Leb {
            signed: false,
            expression: Expression::difference(add, subtract),
        })
    }

    fn section(segment: &str, name: &str) -> Item {
        Item::Directive(Directive::Section {
            segment: segment.into(),
            name: name.into(),
            kind: SectionKind::Data,
        })
    }

    /// A function of `words` instructions, then the table keel writes for it
    /// with `sites` calls and a caught type.
    fn function(name: &str, words: usize, sites: usize, body: impl Fn(usize) -> Item) -> Vec<Item> {
        let l = |what: &str| format!("L{name}_{what}");
        let byte = |byte| Item::Directive(Directive::Bytes(vec![byte]));
        let align = || Item::Directive(Directive::Align(2));
        let mut items = vec![
            section("__TEXT", "__text"),
            align(),
            Item::Label(format!("_{name}")),
            Item::Label(l("begin")),
        ];
        for word in 0..words {
            if word % (words / sites) == 0 && word / (words / sites) < sites {
                items.push(Item::Label(l(&format!("site{}", word / (words / sites)))));
            }
            items.push(body(word));
        }
        items.extend([
            Item::Label(l("end")),
            section("__TEXT", "__gcc_except_tab"),
            align(),
            Item::Label(l("lsda")),
            byte(255),
            byte(155),
            leb(&l("ttbase"), &l("ttref")),
            Item::Label(l("ttref")),
            byte(1),
            leb(&l("cst_end"), &l("cst_begin")),
            Item::Label(l("cst_begin")),
        ]);
        for site in 0..sites {
            let site = l(&format!("site{site}"));
            items.extend([
                leb(&site, &l("begin")),
                leb(&l("end"), &site),
                leb(&l("end"), &l("begin")),
                Item::Directive(Directive::Leb {
                    signed: false,
                    expression: Expression::constant(1),
                }),
            ]);
        }
        items.extend([
            Item::Label(l("cst_end")),
            byte(1),
            byte(0),
            align(),
            Item::Directive(Directive::Bytes(vec![0; 4])),
            Item::Label(l("ttbase")),
            section("__TEXT", "__text"),
        ]);
        items
    }

    fn nop(_: usize) -> Item {
        Item::Directive(Directive::Bytes(vec![0x1f, 0x20, 0x03, 0xd5]))
    }

    fn symbolic(items: &[Item]) -> usize {
        (items.iter())
            .filter(|item| {
                matches!(item, Item::Directive(Directive::Leb { expression, .. })
                    if expression.add.is_some())
            })
            .count()
    }

    fn object(items: Vec<Item>) -> Vec<u8> {
        keel_asm::assemble_program_object(&Program { items }, Default::default()).unwrap()
    }

    #[test]
    fn constants_give_the_bytes_of_the_assembler() {
        // The values and the tables' own sizes go through one to three
        // bytes, and the types' alignment through every remainder.
        let mut resolved = Vec::new();
        let mut original = Vec::new();
        for (index, (words, sites)) in [
            (1, 1),
            (31, 1),
            (32, 1),
            (33, 2),
            (200, 17),
            (4095, 25),
            (4096, 26),
            (4097, 27),
            (9000, 28),
            (9000, 2500),
        ]
        .into_iter()
        .enumerate()
        {
            let items = function(&format!("f{index}"), words, sites, nop);
            assert_eq!(symbolic(&items), 2 + 3 * sites);
            let mut program = Program { items };
            original.extend(program.items.clone());
            resolve(&mut program);
            assert_eq!(symbolic(&program.items), 0, "{words} words, {sites} sites");
            assert_eq!(
                object(program.items.clone()),
                object(original[original.len() - program.items.len()..].to_vec())
            );
            resolved.extend(program.items);
        }
        assert!(object(resolved) == object(original));
    }

    #[test]
    fn unknown_sizes_are_left_to_the_assembler() {
        let text = |word| match word {
            3 => Item::Text("nop\nnop".into()),
            word => nop(word),
        };
        let items = function("f", 8, 1, text);
        let mut program = Program {
            items: items.clone(),
        };
        resolve(&mut program);
        assert_eq!(program.items, items);
        object(items);

        // A label of another chunk.
        let items = vec![Item::Label("La".into()), leb("Lb", "La")];
        let mut program = Program {
            items: items.clone(),
        };
        resolve(&mut program);
        assert_eq!(program.items, items);
    }

    #[test]
    fn widths_are_those_of_the_encoding() {
        for (value, bytes) in [
            (0, 1),
            (127, 1),
            (128, 2),
            (16_383, 2),
            (16_384, 3),
            (u64::MAX, 10),
        ] {
            assert_eq!(width(value), bytes, "{value}");
        }
    }
}
