//! `sort`, for input that fits in memory.
use super::*;

#[derive(Clone, Copy, Default, PartialEq)]
struct Order {
    numeric: bool,
    human: bool,
    fold: bool,
    blanks: bool,
    reverse: bool,
}

impl Order {
    fn set(&mut self, option: char) -> bool {
        match option {
            'n' => self.numeric = true,
            'h' => self.human = true,
            'f' => self.fold = true,
            'b' => self.blanks = true,
            'r' => self.reverse = true,
            _ => return false,
        }
        true
    }
}

struct Key {
    from: usize,
    to: usize,
    order: Order,
}

fn key(text: &str, global: Order) -> Run<Key> {
    let mut own = Order::default();
    let mut field = |text: &str| {
        let digits = text.trim_end_matches(|option: char| option.is_ascii_alphabetic());
        let known = text[digits.len()..].chars().all(|option| own.set(option));
        digits
            .parse::<usize>()
            .ok()
            .filter(|field| known && *field > 0)
    };
    let (from, to) = match text.split_once(',') {
        Some((from, to)) => (field(from), field(to)),
        None => (field(text), Some(usize::MAX)),
    };
    let (Some(from), Some(to)) = (from, to) else {
        return unsupported(format!("the key {text}"));
    };
    Ok(Key {
        from,
        to,
        order: if own == Order::default() { global } else { own },
    })
}

fn is_blank(byte: u8) -> bool {
    byte == b' ' || byte == b'\t'
}

/// The bytes of a line from one field to another. Without a separator a field
/// includes the blanks before it.
fn fields<'a>(line: &'a [u8], key: &Key, separator: Option<u8>) -> &'a [u8] {
    let mut start = None;
    let mut at = 0;
    let mut field = 1;
    loop {
        if field == key.from {
            start = Some(at);
        }
        let mut end = at;
        match separator {
            Some(separator) => {
                while end < line.len() && line[end] != separator {
                    end += 1;
                }
            }
            None => {
                while end < line.len() && is_blank(line[end]) {
                    end += 1;
                }
                while end < line.len() && !is_blank(line[end]) {
                    end += 1;
                }
            }
        }
        if field >= key.to || end >= line.len() {
            return start.map_or(&[], |start| &line[start..end]);
        }
        at = if separator.is_some() { end + 1 } else { end };
        field += 1;
    }
}

struct Number<'a> {
    negative: bool,
    whole: &'a [u8],
    part: &'a [u8],
    unit: usize,
}

fn number(text: &[u8]) -> Number<'_> {
    let text = &text[text.iter().take_while(|byte| is_blank(**byte)).count()..];
    let (negative, text) = match text.strip_prefix(b"-") {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let digits = |text: &[u8]| text.iter().take_while(|byte| byte.is_ascii_digit()).count();
    let (whole, rest) = text.split_at(digits(text));
    let (part, rest) = match rest.strip_prefix(b".") {
        Some(rest) => rest.split_at(digits(rest)),
        None => (&rest[..0], rest),
    };
    let whole = &whole[whole.iter().take_while(|byte| **byte == b'0').count()..];
    let part = &part[..part.len() - part.iter().rev().take_while(|byte| **byte == b'0').count()];
    let unit = rest
        .first()
        .and_then(|unit| {
            b"KMGTPEZYRQ"
                .iter()
                .position(|known| known == unit || (*unit == b'k' && *known == b'K'))
        })
        .map_or(0, |at| at + 1);
    let zero = whole.is_empty() && part.is_empty();
    Number {
        negative: negative && !zero,
        whole,
        part,
        unit: if zero { 0 } else { unit },
    }
}

fn compare_numbers(a: &[u8], b: &[u8], human: bool) -> Ordering {
    let (a, b) = (number(a), number(b));
    let size = |number: &Number<'_>| !(number.whole.is_empty() && number.part.is_empty());
    let sign = |number: &Number<'_>| match (size(number), number.negative) {
        (false, _) => 0,
        (true, true) => -1,
        (true, false) => 1,
    };
    let magnitude = || {
        (if human {
            a.unit.cmp(&b.unit)
        } else {
            Ordering::Equal
        })
        .then_with(|| a.whole.len().cmp(&b.whole.len()))
        .then_with(|| a.whole.cmp(b.whole))
        .then_with(|| a.part.cmp(b.part))
    };
    sign(&a).cmp(&sign(&b)).then_with(|| {
        if a.negative {
            magnitude().reverse()
        } else {
            magnitude()
        }
    })
}

pub(super) fn sort(context: &mut Context<'_>, args: &[String]) -> Run {
    let parsed = parse(
        args,
        "nhfbrusk:t:o:",
        &[
            ("numeric-sort", 'n'),
            ("human-numeric-sort", 'h'),
            ("ignore-case", 'f'),
            ("ignore-leading-blanks", 'b'),
            ("reverse", 'r'),
            ("unique", 'u'),
            ("stable", 's'),
            ("key", 'k'),
            ("field-separator", 't'),
            ("output", 'o'),
        ],
    )?;
    context.sortable()?;
    let mut global = Order::default();
    parsed.options.iter().for_each(|(option, _)| {
        global.set(*option);
    });
    let keys = parsed.options.iter().filter(|(option, _)| *option == 'k');
    let mut keys = keys
        .map(|(_, text)| key(text, global))
        .collect::<Run<Vec<_>>>()?;
    if keys.is_empty() {
        keys.push(Key {
            from: 1,
            to: usize::MAX,
            order: global,
        });
    }
    let orders = || keys.iter().map(|key| key.order).chain([global]);
    if orders().any(|order| order.numeric && order.human) {
        return unsupported("these orders together");
    }
    let separator = match parsed.value('t').map(str::as_bytes) {
        None => None,
        Some([byte]) => Some(*byte),
        Some(_) => return unsupported("this separator"),
    };
    let inputs = parsed.inputs();
    context.readable(&inputs)?;
    if let Some(name) = parsed.value('o') {
        context.readable(&[name.to_owned()])?;
    }
    let mut size = 0;
    for name in inputs.iter().filter(|name| *name != "-") {
        match context.path(name).metadata() {
            Ok(meta) if meta.is_dir() => return unsupported(format!("the directory {name}")),
            Ok(meta) => size += meta.len(),
            Err(error) => {
                context.complain(format_args!("cannot read: {name}: {}", reason(&error)))?;
                return Ok(2);
            }
        }
    }
    if size > context.memory as u64 {
        return unsupported("this much input");
    }
    let mut texts = Vec::new();
    for name in &inputs {
        let mut data = Vec::new();
        let read = match context.open(name) {
            Ok(mut input) => context.read_all(&mut input, &mut data, context.memory)?,
            Err(error) => Err(error),
        };
        if let Err(error) = read {
            context.complain(format_args!("cannot read: {name}: {}", reason(&error)))?;
            return Ok(2);
        }
        if data.last() == Some(&b'\n') {
            data.pop();
        } else if data.is_empty() {
            continue;
        }
        texts.push(data);
    }
    let mut lines: Vec<&[u8]> = texts
        .iter()
        .flat_map(|text| text.split(|byte| *byte == b'\n'))
        .collect();
    context.check()?;
    let whole = keys.len() == 1 && keys[0].from == 1 && keys[0].to == usize::MAX;
    let by_keys = |a: &[u8], b: &[u8]| {
        for key in &keys {
            let part = |line| {
                let part = if whole {
                    line
                } else {
                    fields(line, key, separator)
                };
                let blanks = if key.order.blanks {
                    part.iter().take_while(|byte| is_blank(**byte)).count()
                } else {
                    0
                };
                &part[blanks..]
            };
            let (a, b) = (part(a), part(b));
            let order = if key.order.numeric || key.order.human {
                compare_numbers(a, b, key.order.human)
            } else if key.order.fold {
                a.iter()
                    .map(u8::to_ascii_uppercase)
                    .cmp(b.iter().map(u8::to_ascii_uppercase))
            } else {
                context.compare(a, b)
            };
            if order.is_ne() {
                return if key.order.reverse {
                    order.reverse()
                } else {
                    order
                };
            }
        }
        Ordering::Equal
    };
    let unique = parsed.has('u');
    let stable = unique || parsed.has('s');
    let plain =
        whole && !orders().any(|order| order.numeric || order.human || order.fold || order.blanks);
    if plain && !stable && context.language == Language::Collated {
        // Comparing prepared keys is many times faster than comparing text.
        let mut keys = Vec::new();
        let mut keyed: Vec<_> = lines
            .iter()
            .map(|line| {
                let start = keys.len();
                uucore::i18n::collator::compute_sort_key_utf8(line, &mut keys);
                (start..keys.len(), *line)
            })
            .collect();
        context.check()?;
        keyed.sort_by(|(a, a_line), (b, b_line)| {
            // Equal keys come in the opposite order of their bytes.
            let order = keys[a.clone()]
                .cmp(&keys[b.clone()])
                .then_with(|| b_line.cmp(a_line));
            if global.reverse {
                order.reverse()
            } else {
                order
            }
        });
        lines = keyed.into_iter().map(|(_, line)| line).collect();
    } else {
        lines.sort_by(|a, b| {
            by_keys(a, b).then_with(|| match (stable, global.reverse) {
                (true, _) => Ordering::Equal,
                (false, true) => b.cmp(a),
                (false, false) => a.cmp(b),
            })
        });
    }
    if unique {
        lines.dedup_by(|a, b| by_keys(a, b).is_eq());
    }
    let mut file = match parsed.value('o') {
        Some(name) => match File::create(context.path(name)) {
            Ok(file) => Some(BufWriter::new(file)),
            Err(error) => {
                let message = format!("open failed: {name}: {}", reason(&error));
                drop(lines);
                context.complain(message)?;
                return Ok(2);
            }
        },
        None => None,
    };
    let out: &mut dyn Write = match &mut file {
        Some(file) => file,
        None => &mut context.out,
    };
    for (at, line) in lines.iter().enumerate() {
        if at % 4096 == 0 && (context.ended)() {
            return Err(Stop::Ended);
        }
        out.write_all(line)?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(0)
}
