//! The patterns that Freehand gives to Python's `re`, matched as Python matches them. The names follow the `regex`
//! crate, which FreehandR uses. `tests/regex_parity.py` compares it with Python.
//!
//! It knows only what Freehand's patterns need: characters, classes, groups, `|`, `* + ? {m} {m,} {m,n}` and their
//! lazy forms, `^ $ \b`, and the flags `i` and `s` at the start. `\d` is ASCII only.

pub struct Regex {
    program: Vec<Step>,
    groups: usize,
    fold: bool,
}

struct Set {
    not: bool,
    ranges: Vec<(char, char)>,
    /// `d`, `s`, `w`, and in upper case what is not in them.
    classes: Vec<char>,
}

enum Step {
    One(Set),
    /// Try the first, then the second.
    Split(usize, usize),
    Jump(usize),
    Save(usize),
    Start,
    End,
    Edge,
    Match,
}

enum Node {
    One(Set),
    Start,
    End,
    Edge,
    Group(Box<Node>, usize),
    Sequence(Vec<Node>),
    Either(Vec<Node>),
    Repeat { node: Box<Node>, min: usize, max: Option<usize>, lazy: bool },
}

struct Parser {
    pattern: Vec<char>,
    at: usize,
    groups: usize,
    dot_all: bool,
}

fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn is_word(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// One form for all characters that `re.I` takes for the same.
fn fold(c: char) -> char {
    match c {
        '\u{17f}' => 's',
        '\u{130}' | '\u{131}' => 'i',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

impl Set {
    fn has(&self, c: char) -> bool {
        self.ranges.iter().any(|(from, to)| *from <= c && c <= *to)
            || self.classes.iter().any(|class| match class {
                'd' => c.is_ascii_digit(),
                'D' => !c.is_ascii_digit(),
                's' => is_space(c),
                'S' => !is_space(c),
                'w' => is_word(c),
                _ => !is_word(c),
            })
    }

    fn matches(&self, c: char, ignore_case: bool) -> bool {
        let found = self.has(c)
            || ignore_case && (self.has(fold(c)) || c.to_uppercase().next().is_some_and(|upper| self.has(upper)));
        found != self.not
    }
}

fn just(c: char) -> Set {
    Set { not: false, ranges: vec![(c, c)], classes: vec![] }
}

fn class(name: char) -> Set {
    Set { not: false, ranges: vec![], classes: vec![name] }
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.pattern.get(self.at).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        if found {
            self.at += 1;
        }
        found
    }

    fn next(&mut self) -> Result<char, String> {
        let c = self.peek().ok_or("the pattern ends too early")?;
        self.at += 1;
        Ok(c)
    }

    fn either(&mut self) -> Result<Node, String> {
        let mut choices = vec![self.sequence()?];
        while self.eat('|') {
            choices.push(self.sequence()?);
        }
        Ok(if choices.len() == 1 { choices.remove(0) } else { Node::Either(choices) })
    }

    fn sequence(&mut self) -> Result<Node, String> {
        let mut nodes = vec![];
        while self.peek().is_some_and(|c| c != '|' && c != ')') {
            let node = self.one()?;
            nodes.push(self.repeated(node)?);
        }
        Ok(Node::Sequence(nodes))
    }

    fn number(&mut self) -> Option<usize> {
        let mut digits = String::new();
        while let Some(c) = self.peek().filter(char::is_ascii_digit) {
            digits.push(c);
            self.at += 1;
        }
        digits.parse().ok()
    }

    fn repeated(&mut self, node: Node) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') => {
                self.at += 1;
                let min = self.number().ok_or("a count is missing")?;
                let max = if self.eat(',') { self.number() } else { Some(min) };
                if self.peek() != Some('}') {
                    return Err("a count is not closed".to_string());
                }
                (min, max)
            }
            _ => return Ok(node),
        };
        self.at += 1;
        let lazy = self.eat('?');
        Ok(Node::Repeat { node: Box::new(node), min, max, lazy })
    }

    fn one(&mut self) -> Result<Node, String> {
        Ok(match self.next()? {
            '^' => Node::Start,
            '$' => Node::End,
            '.' if self.dot_all => Node::One(Set { not: true, ranges: vec![], classes: vec![] }),
            '.' => Node::One(Set { not: true, ranges: vec![('\n', '\n')], classes: vec![] }),
            '(' => {
                let plain = self.eat('?');
                if plain && !self.eat(':') {
                    return Err("only (?: is known inside of a pattern".to_string());
                }
                let group = if plain { 0 } else { self.groups + 1 };
                self.groups += usize::from(!plain);
                let node = self.either()?;
                if !self.eat(')') {
                    return Err("a group is not closed".to_string());
                }
                if plain { node } else { Node::Group(Box::new(node), group) }
            }
            '[' => {
                let not = self.eat('^');
                let mut set = Set { not, ranges: vec![], classes: vec![] };
                loop {
                    let c = match self.next()? {
                        ']' => return Ok(Node::One(set)),
                        '\\' => match self.next()? {
                            c if "dDsSwW".contains(c) => {
                                set.classes.push(c);
                                continue;
                            }
                            c => c,
                        },
                        c => c,
                    };
                    let range = self.peek() == Some('-') && self.pattern.get(self.at + 1).is_some_and(|c| *c != ']');
                    if range {
                        self.at += 1;
                        set.ranges.push((c, self.next()?));
                    } else {
                        set.ranges.push((c, c));
                    }
                }
            }
            '\\' => match self.next()? {
                'b' => Node::Edge,
                c if "dDsSwW".contains(c) => Node::One(class(c)),
                'n' => Node::One(just('\n')),
                c if c.is_ascii_alphanumeric() => return Err(format!("\\{c} is not known")),
                c => Node::One(just(c)),
            },
            c if "*+?{".contains(c) => return Err(format!("nothing before {c}")),
            c => Node::One(just(c)),
        })
    }
}

fn compile(node: &Node, program: &mut Vec<Step>) {
    match node {
        Node::One(set) => {
            let set = Set { not: set.not, ranges: set.ranges.clone(), classes: set.classes.clone() };
            program.push(Step::One(set));
        }
        Node::Start => program.push(Step::Start),
        Node::End => program.push(Step::End),
        Node::Edge => program.push(Step::Edge),
        Node::Group(node, group) => {
            program.push(Step::Save(2 * group));
            compile(node, program);
            program.push(Step::Save(2 * group + 1));
        }
        Node::Sequence(nodes) => {
            for node in nodes {
                compile(node, program);
            }
        }
        Node::Either(choices) => {
            let mut ends = vec![];
            for (i, choice) in choices.iter().enumerate() {
                if i + 1 == choices.len() {
                    compile(choice, program);
                    break;
                }
                let split = program.len();
                program.push(Step::Split(split + 1, 0));
                compile(choice, program);
                ends.push(program.len());
                program.push(Step::Jump(0));
                program[split] = Step::Split(split + 1, program.len());
            }
            for end in ends {
                program[end] = Step::Jump(program.len());
            }
        }
        Node::Repeat { node, min, max, lazy } => {
            for _ in 0..*min {
                compile(node, program);
            }
            let split = |inside: usize, after: usize| {
                if *lazy { Step::Split(after, inside) } else { Step::Split(inside, after) }
            };
            match max {
                None => {
                    let start = program.len();
                    program.push(Step::Jump(0));
                    compile(node, program);
                    program.push(Step::Jump(start));
                    program[start] = split(start + 1, program.len());
                }
                Some(max) => {
                    let mut starts = vec![];
                    for _ in *min..*max {
                        starts.push(program.len());
                        program.push(Step::Jump(0));
                        compile(node, program);
                    }
                    for start in starts {
                        program[start] = split(start + 1, program.len());
                    }
                }
            }
        }
    }
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Regex, String> {
        let mut rest = pattern;
        let (mut ignore_case, mut dot_all) = (false, false);
        if let Some((flags, after)) = pattern.strip_prefix("(?").and_then(|flagged| flagged.split_once(')')) {
            if !flags.is_empty() && flags.chars().all(|c| c == 'i' || c == 's') {
                (ignore_case, dot_all, rest) = (flags.contains('i'), flags.contains('s'), after);
            }
        }
        let mut parser = Parser { pattern: rest.chars().collect(), at: 0, groups: 0, dot_all };
        let node = parser.either()?;
        if parser.at < parser.pattern.len() {
            return Err("a group is closed that was not opened".to_string());
        }
        let mut program = vec![];
        compile(&node, &mut program);
        program.push(Step::Match);
        Ok(Regex { program, groups: parser.groups + 1, fold: ignore_case })
    }

    /// The first match from `from` on: where each group starts and ends.
    ///
    /// No step is tried twice at the same place, so the time is at most the pattern's length times the text's, and a
    /// repeated empty match ends.
    fn find(&self, text: &[char], from: usize) -> Option<Vec<Option<usize>>> {
        let width = text.len() + 1;
        let mut seen = vec![false; self.program.len() * (width - from)];
        for start in from..width {
            let mut saves = vec![None; 2 * self.groups];
            saves[0] = Some(start);
            let mut todo = vec![(0, start, saves)];
            while let Some((mut pc, mut at, mut saves)) = todo.pop() {
                loop {
                    let state = pc * (width - from) + at - from;
                    if seen[state] {
                        break;
                    }
                    seen[state] = true;
                    let goes_on = match &self.program[pc] {
                        Step::Match => {
                            saves[1] = Some(at);
                            return Some(saves);
                        }
                        Step::One(set) => {
                            let found = text.get(at).is_some_and(|c| set.matches(*c, self.fold));
                            at += usize::from(found);
                            found
                        }
                        Step::Split(first, second) => {
                            todo.push((*second, at, saves.clone()));
                            pc = *first;
                            continue;
                        }
                        Step::Jump(to) => {
                            pc = *to;
                            continue;
                        }
                        Step::Save(slot) => {
                            saves[*slot] = Some(at);
                            true
                        }
                        Step::Start => at == 0,
                        // Python's `$` also matches before a newline at the end.
                        Step::End => at == text.len() || at + 1 == text.len() && text[at] == '\n',
                        Step::Edge => {
                            let before = at > 0 && is_word(text[at - 1]);
                            before != text.get(at).is_some_and(|c| is_word(*c))
                        }
                    };
                    if !goes_on {
                        break;
                    }
                    pc += 1;
                }
            }
        }
        None
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.find(&text.chars().collect::<Vec<_>>(), 0).is_some()
    }

    /// The first match and its groups. A group that took no part is empty.
    pub fn captures(&self, text: &str) -> Option<Vec<String>> {
        let text: Vec<char> = text.chars().collect();
        let saves = self.find(&text, 0)?;
        Some(
            saves
                .chunks(2)
                .map(|both| match (both[0], both[1]) {
                    (Some(from), Some(to)) => text[from..to].iter().collect(),
                    _ => String::new(),
                })
                .collect(),
        )
    }

    /// Every match replaced by `with`, which is taken as it is.
    pub fn replace_all(&self, text: &str, with: &str) -> String {
        let text: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut at = 0;
        while let Some(saves) = self.find(&text, at) {
            let (from, to) = (saves[0].unwrap(), saves[1].unwrap());
            out.extend(&text[at..from]);
            out.push_str(with);
            at = to;
            if from == to {
                if at == text.len() {
                    return out;
                }
                out.push(text[at]);
                at += 1;
            }
        }
        out.extend(&text[at..]);
        out
    }
}
