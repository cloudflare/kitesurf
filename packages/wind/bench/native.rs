// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::{Cell, RefCell};
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::process::ExitCode;
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use wind::error::{ErrorKind, JsError as WindError};
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{NativeFnPtr, Vm};

// Use Wind's native small-block slab allocator in the benchmark binary while
// keeping the library crate free of a global allocator.
#[global_allocator]
static ALLOCATOR: wind::SmallAlloc = wind::SmallAlloc;

const BENCH_SEED: u64 = 0x57_49_4e_44_42_45_4e_43;

static ORIGIN: OnceLock<Instant> = OnceLock::new();

enum Output {
    Direct,
    Buffered(Vec<String>),
}

thread_local! {
    static RANDOM_STATE: Cell<u64> = const { Cell::new(0x9E37_79B9_7F4A_7C15) };
    static OUTPUT: RefCell<Output> = const { RefCell::new(Output::Direct) };
}

struct Host;

impl HostHooks<Vm> for Host {
    fn queues_microtasks(&self) -> bool {
        false
    }

    fn now_ms(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as f64)
            .unwrap_or(0.0)
    }

    // xorshift64 from the same fixed seed as lib.rs so every run of a workload
    // executes the exact same branches as the Wasm harness.
    fn random_f64(&mut self) -> f64 {
        let mut state = RANDOM_STATE.get();
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        RANDOM_STATE.set(state);
        (state >> 11) as f64 / (1u64 << 53) as f64
    }
}

type Native = Result<Value, WindError>;

fn text(vm: &Vm, value: Option<&Value>) -> String {
    let id = value.and_then(|value| value.as_string());
    id.map(|id| String::from_utf16_lossy(&vm.heap.string_code_units(id)))
        .unwrap_or_default()
}

fn native_print(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, args: &[Value]) -> Native {
    let line = text(vm, args.first());
    OUTPUT.with(|output| {
        let mut guard = output.borrow_mut();
        match &mut *guard {
            Output::Direct => println!("{line}"),
            Output::Buffered(lines) => lines.push(line),
        }
        drop(guard);
    });
    Ok(Value::UNDEFINED)
}

fn native_now(_: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, _: &[Value]) -> Native {
    let ms = ORIGIN.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0;
    Ok(Value::from_number(ms))
}

fn native_read_text(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, args: &[Value]) -> Native {
    let path = text(vm, args.first());
    let mut content = fs::read_to_string(&path)
        .map_err(|err| WindError::new(ErrorKind::Error, format!("read_text {path}: {err}")))?;
    // Matches lib.rs so large files move into the arena without allocator slack.
    // Shrinking first avoids carrying excess capacity across reads.
    content.shrink_to_fit();
    let id = vm.heap.alloc_string(content);
    Ok(Value::from_string(id))
}

fn native_read_bytes(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, args: &[Value]) -> Native {
    let path = text(vm, args.first());
    let content = fs::read(&path)
        .map_err(|err| WindError::new(ErrorKind::Error, format!("read_bytes {path}: {err}")))?;
    Ok(Value::from_string(vm.heap.alloc_latin1(&content)))
}

struct Session {
    engine: wind::Engine,
}

impl Session {
    fn new() -> Self {
        // A fixed seed keeps runs reproducible and aligned with lib.rs; pages draw
        // their hash seed from platform entropy instead.
        wind::set_seed_source(|| BENCH_SEED);
        let mut engine = wind::Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let natives: [(&str, NativeFnPtr); 4] = [
            ("__print", native_print),
            ("__now", native_now),
            ("__readText", native_read_text),
            ("__readBytes", native_read_bytes),
        ];
        for (name, function) in natives {
            let atom = vm.atoms.intern(name);
            let function = vm.register_native(atom, function);
            vm.declare_global(atom, function, true);
        }
        // Pages run with a finite fuel budget and deferred compilation above the
        // shared threshold; matching both keeps loop checks and parsing identical.
        vm.reset_fuel(1 << 60);
        vm.enable_lazy_compilation(Vm::DEFAULT_LAZY_MIN_BYTES);
        Self { engine }
    }

    fn eval(&mut self, source: String, url: &str) -> Option<String> {
        let vm = &mut self.engine.realm_mut().vm;
        let result = vm
            .eval_source_named_owned(&mut Host, source, Some(url))
            .and_then(|value| wind::finish_job(vm, &mut Host, value, usize::MAX));
        let error = result.err()?;
        let stack = error.stack.as_deref().unwrap_or("");
        Some(format!("{error}\n{stack}"))
    }
}

fn take_printed() -> Vec<String> {
    OUTPUT.with(|output| {
        let mut guard = output.borrow_mut();
        let lines = match &mut *guard {
            Output::Direct => Vec::new(),
            Output::Buffered(lines) => std::mem::take(lines),
        };
        drop(guard);
        lines
    })
}

fn run_files(session: &mut Session, paths: &[String]) -> ExitCode {
    for path in paths {
        let source = match fs::read_to_string(path) {
            Ok(source) => source,
            Err(err) => {
                eprintln!("read {path}: {err}");
                return ExitCode::FAILURE;
            }
        };
        if let Some(error) = session.eval(source, path) {
            println!("ERROR {error}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn read_request(
    reader: &mut impl BufRead,
    header: &mut String,
) -> io::Result<Option<(String, String)>> {
    header.clear();
    if reader.read_line(header)? == 0 {
        return Ok(None);
    }
    let line = header.trim_end_matches(['\n', '\r']);
    let (len_text, url) = line
        .split_once(' ')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("bad header: {line}")))?;
    let len: usize = len_text
        .parse()
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, format!("bad length: {err}")))?;
    let mut bytes = vec![0u8; len];
    reader.read_exact(&mut bytes)?;
    let source = String::from_utf8(bytes)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, format!("bad utf8: {err}")))?;
    Ok(Some((source, url.to_owned())))
}

fn write_answer(out: &mut impl Write, ns: u128, error: Option<&str>) -> io::Result<()> {
    for line in take_printed() {
        writeln!(out, "P {}", line.len())?;
        out.write_all(line.as_bytes())?;
        out.write_all(b"\n")?;
    }
    match error {
        None => writeln!(out, "D {ns}")?,
        Some(message) => {
            writeln!(out, "E {ns} {}", message.len())?;
            out.write_all(message.as_bytes())?;
            out.write_all(b"\n")?;
        }
    }
    out.flush()
}

fn run_protocol(session: &mut Session) -> io::Result<()> {
    OUTPUT.with(|output| {
        let mut guard = output.borrow_mut();
        *guard = Output::Buffered(Vec::new());
        drop(guard);
    });
    let mut reader = BufReader::new(io::stdin().lock());
    let mut writer = BufWriter::new(io::stdout().lock());
    let mut header = String::new();
    while let Some((source, url)) = read_request(&mut reader, &mut header)? {
        let start = Instant::now();
        let error = session.eval(source, &url);
        let ns = start.elapsed().as_nanos();
        write_answer(&mut writer, ns, error.as_deref())?;
    }
    Ok(())
}

fn main() -> ExitCode {
    ORIGIN.get_or_init(Instant::now);
    let mut session = Session::new();
    let args: Vec<String> = env::args().skip(1).collect();
    if !args.is_empty() {
        return run_files(&mut session, &args);
    }
    if let Err(err) = run_protocol(&mut session) {
        eprintln!("{err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
