//! A small option parser: `--name value`, `--flag`, and positionals.

pub struct Args {
    pub positional: Vec<String>,
    options: Vec<(String, Option<String>)>,
}

const FLAGS: [&str; 5] = ["json", "ops", "no-checksum", "no-size", "stdout"];
const VALUES: [&str; 12] = [
    "format",
    "level",
    "threads",
    "output",
    "dict",
    "max-output",
    "max-window",
    "long",
    "size",
    "id",
    "frame",
    "range",
];

impl Args {
    pub fn parse(argv: &[String]) -> Result<Args, String> {
        let mut a = Args {
            positional: vec![],
            options: vec![],
        };
        let mut it = argv.iter();
        while let Some(s) = it.next() {
            let name = match s.as_str() {
                "-f" => "format",
                "-l" => "level",
                "-t" => "threads",
                "-o" => "output",
                "-D" => "dict",
                "-c" => "stdout",
                s if s.starts_with("--") => &s[2..],
                s if s.starts_with('-') && s.len() > 1 => return Err(format!("unknown option {s}")),
                s => {
                    a.positional.push(s.to_string());
                    continue;
                }
            };
            if FLAGS.contains(&name) {
                a.options.push((name.to_string(), None));
            } else if VALUES.contains(&name) {
                let v = it.next().ok_or(format!("--{name} needs a value"))?;
                a.options.push((name.to_string(), Some(v.clone())));
            } else {
                return Err(format!("unknown option --{name}"));
            }
        }
        Ok(a)
    }
    pub fn flag(&self, name: &str) -> bool {
        self.options.iter().any(|o| o.0 == name)
    }
    pub fn get(&self, name: &str) -> Option<&str> {
        self.options
            .iter()
            .rev()
            .find(|o| o.0 == name)
            .and_then(|o| o.1.as_deref())
    }
    pub fn number<T: std::str::FromStr>(&self, name: &str) -> Result<Option<T>, String> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => v
                .parse()
                .map(Some)
                .map_err(|_| format!("--{name}: {v} is not a valid number")),
        }
    }
    pub fn threads(&self) -> Result<usize, String> {
        Ok(self.number::<usize>("threads")?.unwrap_or(1).clamp(1, 64))
    }
}
