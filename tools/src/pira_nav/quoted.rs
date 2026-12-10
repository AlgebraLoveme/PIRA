#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Dialect {
    Yaml,
    // HCL labels historically accept the same escapes as TOML basic keys.
    TomlStyle,
    EcmaScript,
    R,
}

pub(crate) fn decode(raw: &str, dialect: Dialect) -> Option<String> {
    let value = raw.trim();
    if dialect == Dialect::R {
        return decode_r_string(value);
    }
    let yaml = dialect == Dialect::Yaml;
    let javascript = dialect == Dialect::EcmaScript;
    if value.starts_with('\'') && value.ends_with('\'') {
        let body = value.get(1..value.len().checked_sub(1)?)?;
        if !yaml && !javascript {
            return Some(body.to_owned());
        }
        if yaml {
            return Some(fold_yaml_flow(&body.replace("''", "'")));
        }
    } else if !(value.starts_with('"') && value.ends_with('"')) {
        return yaml.then(|| fold_yaml_flow(value));
    }
    let body = value.get(1..value.len().checked_sub(1)?)?;
    // Normalize physical YAML line endings before flow folding, not decoded escapes.
    let normalized;
    let body = if yaml {
        normalized = body.replace("\r\n", "\n").replace('\r', "\n");
        normalized.as_str()
    } else {
        body
    };
    let mut chars = body.chars().peekable();
    let mut output = String::new();
    while let Some(character) = chars.next() {
        match character {
            '\n' if yaml => fold_yaml_break(&mut chars, &mut output),
            ' ' | '\t' if yaml => {
                let mut space = String::from(character);
                while matches!(chars.peek(), Some(' ' | '\t')) {
                    space.push(chars.next()?);
                }
                if chars.peek() != Some(&'\n') {
                    output.push_str(&space);
                }
            }
            '\\' => {
                let escaped = chars.next()?;
                let decoded = match escaped {
                    '\r' if javascript => {
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                        continue;
                    }
                    '\n' if yaml || javascript => {
                        if yaml {
                            while matches!(chars.peek(), Some(' ' | '\t' | '\n')) {
                                if chars.next()? == '\n' {
                                    output.push('\n');
                                }
                            }
                        }
                        continue;
                    }
                    '\u{2028}' | '\u{2029}' if javascript => continue,
                    '0' if yaml || javascript => '\0',
                    'a' if yaml => '\u{7}',
                    'b' => '\u{8}',
                    't' => '\t',
                    'n' => '\n',
                    'v' if yaml || javascript => '\u{b}',
                    'f' => '\u{c}',
                    'r' => '\r',
                    'e' if yaml => '\u{1b}',
                    ' ' | '\t' if yaml => escaped,
                    '"' | '\\' => escaped,
                    '/' if yaml || javascript => '/',
                    '\'' if javascript => '\'',
                    'N' if yaml => '\u{85}',
                    '_' if yaml => '\u{a0}',
                    'L' if yaml => '\u{2028}',
                    'P' if yaml => '\u{2029}',
                    'x' if yaml || javascript => decode_hex(&mut chars, 2)?,
                    'u' if javascript && chars.peek() == Some(&'{') => {
                        chars.next();
                        let mut digits = String::new();
                        while chars.peek() != Some(&'}') {
                            digits.push(chars.next()?);
                        }
                        chars.next();
                        char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?
                    }
                    'u' => {
                        let high = hex_value(&mut chars, 4)?;
                        let scalar = if javascript && (0xd800..=0xdbff).contains(&high) {
                            if chars.next()? != '\\' || chars.next()? != 'u' {
                                return None;
                            }
                            let low = hex_value(&mut chars, 4)?;
                            if !(0xdc00..=0xdfff).contains(&low) {
                                return None;
                            }
                            0x10000 + ((high - 0xd800) << 10) + low - 0xdc00
                        } else {
                            high
                        };
                        char::from_u32(scalar)?
                    }
                    'U' if !javascript => decode_hex(&mut chars, 8)?,
                    other if javascript && !other.is_ascii_digit() => other,
                    _ => return None,
                };
                output.push(decoded);
            }
            other => output.push(other),
        }
    }
    Some(output)
}

// R byte escapes are bytes, not Unicode scalar escapes; decode the final UTF-8 name.
fn decode_r_string(value: &str) -> Option<String> {
    let quote = value.chars().next()?;
    if !matches!(quote, '\'' | '"' | '`') || !value.ends_with(quote) {
        return None;
    }
    let body = value.get(1..value.len().checked_sub(1)?)?;
    let mut chars = body.chars().peekable();
    let mut output = Vec::new();
    while let Some(character) = chars.next() {
        let character = if character == '\\' {
            match chars.next()? {
                'a' => '\u{7}',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'v' => '\u{b}',
                '\\' => '\\',
                '\'' => '\'',
                '"' => '"',
                '`' => '`',
                first @ '0'..='7' => {
                    let mut byte = first.to_digit(8)?;
                    for _ in 0..2 {
                        let Some(digit) = chars.peek().and_then(|c| c.to_digit(8)) else {
                            break;
                        };
                        chars.next();
                        byte = byte * 8 + digit;
                    }
                    output.push(u8::try_from(byte).ok()?);
                    continue;
                }
                'x' => {
                    output.push(u8::try_from(variable_hex(&mut chars, 2, false)?).ok()?);
                    continue;
                }
                escape @ ('u' | 'U') if quote != '`' => {
                    let braced = chars.peek() == Some(&'{');
                    if braced {
                        chars.next();
                    }
                    char::from_u32(variable_hex(
                        &mut chars,
                        if escape == 'u' { 4 } else { 8 },
                        braced,
                    )?)?
                }
                _ => return None,
            }
        } else {
            character
        };
        output.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
    }
    (!output.contains(&0))
        .then(|| String::from_utf8(output).ok())
        .flatten()
}

fn variable_hex(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    max: usize,
    braced: bool,
) -> Option<u32> {
    let mut value = 0u32;
    let mut count = 0;
    while count < max {
        let Some(digit) = chars.peek().and_then(|c| c.to_digit(16)) else {
            break;
        };
        chars.next();
        value = value.checked_mul(16)?.checked_add(digit)?;
        count += 1;
    }
    if count == 0 || (braced && chars.next()? != '}') {
        return None;
    }
    Some(value)
}

fn hex_value(chars: &mut impl Iterator<Item = char>, count: usize) -> Option<u32> {
    let mut value = 0u32;
    for _ in 0..count {
        value = value * 16 + chars.next()?.to_digit(16)?;
    }
    Some(value)
}

fn decode_hex(chars: &mut impl Iterator<Item = char>, count: usize) -> Option<char> {
    char::from_u32(hex_value(chars, count)?)
}

fn fold_yaml_break(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, output: &mut String) {
    let mut breaks = 1;
    while matches!(chars.peek(), Some(' ' | '\t' | '\n')) {
        if chars.next() == Some('\n') {
            breaks += 1;
        }
    }
    if breaks == 1 {
        output.push(' ');
    } else {
        output.extend(std::iter::repeat_n('\n', breaks - 1));
    }
}

fn fold_yaml_flow(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut chars = normalized.chars().peekable();
    let mut output = String::new();
    while let Some(character) = chars.next() {
        match character {
            '\n' => fold_yaml_break(&mut chars, &mut output),
            ' ' | '\t' => {
                let mut space = String::from(character);
                while matches!(chars.peek(), Some(' ' | '\t')) {
                    space.push(chars.next().unwrap());
                }
                if chars.peek() != Some(&'\n') {
                    output.push_str(&space);
                }
            }
            other => output.push(other),
        }
    }
    output
}
