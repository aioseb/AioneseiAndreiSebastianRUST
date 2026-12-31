use serde_json::Value;

const STYLES: [&str; 6] = [
    "color",
    "bold",
    "italic",
    "underlined",
    "strikethrough",
    "obfuscated",
];

// Maps legacy codes to ANSI format
// On reset it switches to default format
fn legacy_code_to_ansi(code: char) -> String {
    match code.to_ascii_lowercase() {
        // Color codes (every color code resets format)
        '0' => String::from("\x1b[0;30m"), // Black
        '1' => String::from("\x1b[0;34m"), // Dark blue
        '2' => String::from("\x1b[0;32m"), // Dark green
        '3' => String::from("\x1b[0;36m"), // Dark aqua
        '4' => String::from("\x1b[0;31m"), // Dark red
        '5' => String::from("\x1b[0;35m"), // Dark purple
        '6' => String::from("\x1b[0;33m"), // Gold
        '7' => String::from("\x1b[0;37m"), // Gray
        '8' => String::from("\x1b[0;90m"), // Dark gray
        '9' => String::from("\x1b[0;94m"), // Blue
        'a' => String::from("\x1b[0;92m"), // Green
        'b' => String::from("\x1b[0;96m"), // Aqua
        'c' => String::from("\x1b[0;91m"), // Red
        'd' => String::from("\x1b[0;95m"), // Light purple
        'e' => String::from("\x1b[0;93m"), // Yellow
        'f' => String::from("\x1b[0;97m"), // White

        // Format codes
        'k' => String::from("\x1b[5m"), // Blink
        'l' => String::from("\x1b[1m"), // Bold
        'm' => String::from("\x1b[9m"), // Strikethrough
        'n' => String::from("\x1b[4m"), // Underline
        'o' => String::from("\x1b[3m"), // Italic
        'r' => String::from("\x1b[0m"), // Reset

        // Ignore unknown codes
        _ => String::new(),
    }
}

// Maps JSON predefined colors and hex to ANSI
fn color_to_ansi(color: &str) -> String {
    match color {
        "black" => String::from("\x1b[30m"),
        "dark_blue" => String::from("\x1b[34m"),
        "dark_green" => String::from("\x1b[32m"),
        "dark_aqua" => String::from("\x1b[36m"),
        "dark_red" => String::from("\x1b[31m"),
        "dark_purple" => String::from("\x1b[35m"),
        "gold" => String::from("\x1b[33m"),
        "gray" => String::from("\x1b[37m"),
        "dark_gray" => String::from("\x1b[90m"),
        "blue" => String::from("\x1b[94m"),
        "green" => String::from("\x1b[92m"),
        "aqua" => String::from("\x1b[96m"),
        "red" => String::from("\x1b[91m"),
        "light_purple" => String::from("\x1b[95m"),
        "yellow" => String::from("\x1b[93m"),
        "white" => String::from("\x1b[97m"),
        _ => match parse_hex(color) {
            Some((r, g, b)) => format!("\x1b[38;2;{r};{g};{b}m"),
            None => String::new(), // unknown color
        },
    }
}

// Turns legacy color code text into ANSI format
// Default color is also passed
fn legacy_to_ansi(text: &str, base: &str) -> String {
    let mut out: String = String::new();
    let mut parts = text.split('§');

    // Skip the first part, the one without legacy code
    out.push_str(parts.next().unwrap_or(""));

    // In legacy code, every '§' is followed by a character which describes the format.
    // So, every part is preceded by one single character
    for part in parts {
        // If code cannot be retrieved, reset the format
        let code: char = part.chars().next().unwrap_or('r');
        if code.eq_ignore_ascii_case(&'r') {
            out.push_str(base);
        } else {
            out.push_str(&legacy_code_to_ansi(code));
        }
        out.push_str(part.get(code.len_utf8()..).unwrap_or(""));
    }

    // Reset format
    out.push_str(legacy_code_to_ansi('r').as_str());
    out
}

// Parses #RRGGBB
fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let part = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    Some((part(0)?, part(2)?, part(4)?))
}

// Maps JSON styles to ANSI
fn style_to_ansi(style: &str) -> String {
    match style {
        "bold" => String::from("\x1b[1m"),
        "italic" => String::from("\x1b[3m"),
        "underlined" => String::from("\x1b[4m"),
        "strikethrough" => String::from("\x1b[9m"),
        "obfuscated" => String::from("\x1b[5m"),
        "reset" => String::from("\x1b[0m"),
        _ => String::from(""),
    }
}

// Handles %s and %N$s
fn fill(mut t: &str, args: &[String], style: &Value, out: &mut String) {
    let mut next = 0;
    while let Some((before, after)) = t.split_once('%') {
        push_styled(before, style, out);
        let index;
        if let Some(rest) = after.strip_prefix('s') {
            (index, t) = (next, rest);
            next += 1;
        } else if let Some((Ok(n), rest)) =
            after.split_once("$s").map(|(n, r)| (n.parse::<usize>(), r))
        {
            (index, t) = (n.saturating_sub(1), rest);
        } else if let Some(rest) = after.strip_prefix('%') {
            push_styled("%", style, out);
            t = rest;
            continue; // no argument for %%
        } else {
            push_styled("%", style, out);
            t = after;
            continue;
        }
        if let Some(arg) = args.get(index) {
            out.push_str(arg);
        }
    }
    push_styled(t, style, out);
}

// Pushes into 'out' ANSI formatted text
fn push_styled(text: &str, style: &Value, out: &mut String) {
    let mut base = String::from("\x1b[0m");
    if let Some(color) = style["color"].as_str() {
        base.push_str(&color_to_ansi(color));
    }

    for key in &STYLES[1..] {
        if style[*key].as_bool() == Some(true) {
            base.push_str(&style_to_ansi(key));
        }
    }

    out.push_str(&base);
    out.push_str(&legacy_to_ansi(text, &base));
    out.push_str("\x1b[0m");
}

// Renders received JSON and outputs text in ANSI format
// Supports legacy code format and modern JSON format at the same time
pub fn render(value: &Value, parent: &Value, out: &mut String) {
    let mut style: Value = parent.clone();
    for key in STYLES {
        if let Some(v) = value.get(key) {
            style[key] = v.clone();
        }
    }

    match value {
        Value::String(text) => push_styled(text, &style, out),
        Value::Array(values) => {
            // The first object in an array is the parent for the other elements in the array
            if let Some((first, rest)) = values.split_first() {
                render(first, parent, out);

                let mut base = parent.clone();
                for key in STYLES {
                    if let Some(v) = first.get(key) {
                        base[key] = v.clone();
                    }
                }

                // Render the rest of the components
                for child in rest {
                    render(child, &base, out);
                }
            }
        }
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                // Found chat text; add it
                push_styled(text, &style, out);
            }
            if let Some(key) = map.get("translate").and_then(Value::as_str) {
                // Extract translation from a JSON file
                // (as of now only English US is supported)
                let text = std::fs::read_to_string("languages/en_US.json").unwrap_or("".into());
                let v: Value = serde_json::from_str(&text).unwrap_or("".into());

                // Extract args from the "with" field
                let mut args = Vec::new();
                if let Some(with) = map.get("with").and_then(Value::as_array) {
                    for a in with {
                        let mut s = String::new();
                        render(a, &style, &mut s);
                        args.push(s);
                    }
                }

                // Translate given key; otherwise print the key explicitly
                match v.get(key).and_then(Value::as_str) {
                    Some(t) => fill(t, &args, &style, out),
                    None => {
                        push_styled(&format!("[{key}] "), &style, out);
                        out.push_str(&args.join(" "));
                    }
                }
            }
            if let Some(extra) = map.get("extra").and_then(Value::as_array) {
                // Text may be in the "extra" : values object
                for child in extra {
                    render(child, &style, out);
                }
            }
        }
        // Ignore the rest of Value types
        _ => {}
    }
}
