use dynasmrt::{dynasm, DynasmApi};

use std::env;
use std::fs::File;
use std::io::prelude::*;
use std::io;
use std::mem;
use std::panic::{self, AssertUnwindSafe};

use sexp::Atom::*;
use sexp::*;

use im::HashMap;

#[derive(Debug, Clone)]
enum Val {
    Reg(Reg),
    Imm(i32),
    RegOffset(Reg, i32),
}

#[derive(Debug, Clone)]
enum Reg {
    RAX,
    RSP,
    RDI,
}

#[derive(Debug)]
enum Instr {
    IMov(Val, Val),
    IAdd(Val, Val),
    ISub(Val, Val),
    IMul(Val, Val),
}

#[derive(Debug)]
enum Op1 {
    Add1,
    Sub1,
}

#[derive(Debug)]
enum Op2 {
    Plus,
    Minus,
    Times,
}

#[derive(Debug)]
enum Expr {
    Number(i32),
    Id(String),
    Let(Vec<(String, Expr)>, Box<Expr>),
    UnOp(Op1, Box<Expr>),
    BinOp(Op2, Box<Expr>, Box<Expr>),
}

const RESERVED_WORDS: [&str; 6] = ["let", "add1", "sub1", "+", "-", "*"];

fn parse_id(name: &str) -> String {
    if RESERVED_WORDS.contains(&name) {
        panic!("Invalid identifier: `{}` is a reserved word", name);
    }
    name.to_string()
}

fn parse_expr(s: &Sexp) -> Expr {
    match s {
        Sexp::Atom(I(n)) => match i32::try_from(*n) {
            Ok(n) => Expr::Number(n),
            Err(_) => panic!("Invalid number: {} does not fit in an i32", n),
        },
        Sexp::Atom(S(name)) => Expr::Id(parse_id(name)),
        Sexp::Atom(F(f)) => panic!("Invalid number: {} is not an integer", f),
        Sexp::List(items) => match items.as_slice() {
            [Sexp::Atom(S(op)), args @ ..] => match (op.as_str(), args) {
                ("add1", [e]) => Expr::UnOp(Op1::Add1, Box::new(parse_expr(e))),
                ("sub1", [e]) => Expr::UnOp(Op1::Sub1, Box::new(parse_expr(e))),
                ("+", [e1, e2]) => Expr::BinOp(Op2::Plus, Box::new(parse_expr(e1)), Box::new(parse_expr(e2))),
                ("-", [e1, e2]) => Expr::BinOp(Op2::Minus, Box::new(parse_expr(e1)), Box::new(parse_expr(e2))),
                ("*", [e1, e2]) => Expr::BinOp(Op2::Times, Box::new(parse_expr(e1)), Box::new(parse_expr(e2))),
                ("let", [Sexp::List(bindings), body]) => {
                    if bindings.is_empty() {
                        panic!("Invalid let: needs at least one binding: {}", s);
                    }
                    Expr::Let(bindings.iter().map(parse_bind).collect(), Box::new(parse_expr(body)))
                }
                _ => panic!("Invalid expression: {}", s),
            },
            _ => panic!("Invalid expression: {}", s),
        },
    }
}

fn parse_bind(s: &Sexp) -> (String, Expr) {
    match s {
        Sexp::List(items) => match items.as_slice() {
            [Sexp::Atom(S(name)), e] => (parse_id(name), parse_expr(e)),
            _ => panic!("Invalid binding: {}", s),
        },
        _ => panic!("Invalid binding: {}", s),
    }
}

// Stack slot `si` (1, 2, ...) lives at [rsp - 8*si]. We never call out of our
// generated code, so everything below rsp is ours to use.
fn stack_slot(si: i32) -> Val {
    Val::RegOffset(Reg::RSP, -8 * si)
}

// Generates code that leaves the value of `e` in rax. `si` is the first free
// stack slot, and `env` maps each variable in scope to where it lives (a stack
// slot for `let` variables, or a heap slot for REPL `define`s).
fn compile_to_instrs(e: &Expr, si: i32, env: &HashMap<String, Val>) -> Vec<Instr> {
    match e {
        Expr::Number(n) => vec![Instr::IMov(Val::Reg(Reg::RAX), Val::Imm(*n))],
        Expr::Id(name) => match env.get(name) {
            Some(loc) => vec![Instr::IMov(Val::Reg(Reg::RAX), loc.clone())],
            None => panic!("Unbound variable identifier {}", name),
        },
        Expr::UnOp(op, arg) => {
            let mut instrs = compile_to_instrs(arg, si, env);
            instrs.push(match op {
                Op1::Add1 => Instr::IAdd(Val::Reg(Reg::RAX), Val::Imm(1)),
                Op1::Sub1 => Instr::ISub(Val::Reg(Reg::RAX), Val::Imm(1)),
            });
            instrs
        }
        Expr::BinOp(op, e1, e2) => {
            // Boa has no side effects, so evaluation order is unobservable. Doing
            // the right operand first means the left ends up in rax, and
            // `op rax, [slot]` then computes `e1 op e2` even for subtraction.
            let mut instrs = compile_to_instrs(e2, si, env);
            instrs.push(Instr::IMov(stack_slot(si), Val::Reg(Reg::RAX)));
            instrs.extend(compile_to_instrs(e1, si + 1, env));
            let rax = Val::Reg(Reg::RAX);
            instrs.push(match op {
                Op2::Plus => Instr::IAdd(rax, stack_slot(si)),
                Op2::Minus => Instr::ISub(rax, stack_slot(si)),
                Op2::Times => Instr::IMul(rax, stack_slot(si)),
            });
            instrs
        }
        Expr::Let(bindings, body) => {
            let mut seen = std::collections::HashSet::new();
            let mut env = env.clone();
            let mut si = si;
            let mut instrs = Vec::new();
            for (name, init) in bindings {
                if !seen.insert(name) {
                    panic!("Duplicate binding: {}", name);
                }
                // `init` sees earlier bindings of this let, but not `name` itself.
                instrs.extend(compile_to_instrs(init, si, &env));
                instrs.push(Instr::IMov(stack_slot(si), Val::Reg(Reg::RAX)));
                env = env.update(name.clone(), stack_slot(si));
                si += 1;
            }
            instrs.extend(compile_to_instrs(body, si, &env));
            instrs
        }
    }
}

fn reg_to_str(r: &Reg) -> &'static str {
    match r {
        Reg::RAX => "rax",
        Reg::RSP => "rsp",
        Reg::RDI => "rdi",
    }
}

fn val_to_str(v: &Val) -> String {
    match v {
        Val::Reg(r) => reg_to_str(r).to_string(),
        Val::Imm(n) => n.to_string(),
        Val::RegOffset(r, off) if *off < 0 => format!("[{} - {}]", reg_to_str(r), -off),
        Val::RegOffset(r, off) => format!("[{} + {}]", reg_to_str(r), off),
    }
}

fn instr_to_str(i: &Instr) -> String {
    match i {
        Instr::IMov(dst, src) => format!("mov {}, {}", val_to_str(dst), val_to_str(src)),
        Instr::IAdd(dst, src) => format!("add {}, {}", val_to_str(dst), val_to_str(src)),
        Instr::ISub(dst, src) => format!("sub {}, {}", val_to_str(dst), val_to_str(src)),
        Instr::IMul(dst, src) => format!("imul {}, {}", val_to_str(dst), val_to_str(src)),
    }
}

fn compile(e: &Expr) -> String {
    compile_to_instrs(e, 1, &HashMap::new())
        .iter()
        .map(instr_to_str)
        .collect::<Vec<_>>()
        .join("\n  ")
}

// Extra credit: an interactive REPL that JIT-compiles each line with dynasm.
//
// The generated code is `extern "C" fn(*mut i64) -> i64`: the pointer arrives
// in rdi and points at `globals`, a heap array holding every `define`d variable
// (variable k lives at [rdi + 8*k]). The result comes back in rax.

// `define` only makes sense at the top level, so it is a REPL form, not an `Expr`.
enum Repl {
    Define(String, Expr),
    Eval(Expr),
}

fn parse_repl(s: &Sexp) -> Repl {
    match s {
        Sexp::List(items) => match items.as_slice() {
            [Sexp::Atom(S(op)), Sexp::Atom(S(name)), e] if op == "define" => {
                Repl::Define(parse_id(name), parse_expr(e))
            }
            [Sexp::Atom(S(op)), ..] if op == "define" => panic!("Invalid define: {}", s),
            _ => Repl::Eval(parse_expr(s)),
        },
        _ => Repl::Eval(parse_expr(s)),
    }
}

// x86-64 register numbers, as dynasm's dynamic `Rq(..)` operand expects.
fn reg_index(r: &Reg) -> u8 {
    match r {
        Reg::RAX => 0,
        Reg::RSP => 4,
        Reg::RDI => 7,
    }
}

// Mirrors `instr_to_str`, but emits machine code instead of text. Only the
// operand shapes our compiler actually produces are supported.
fn emit(ops: &mut dynasmrt::x64::Assembler, i: &Instr) {
    match i {
        Instr::IMov(Val::Reg(d), Val::Imm(n)) => {
            dynasm!(ops ; .arch x64 ; mov Rq(reg_index(d)), *n)
        }
        Instr::IMov(Val::Reg(d), Val::RegOffset(b, off)) => {
            dynasm!(ops ; .arch x64 ; mov Rq(reg_index(d)), [Rq(reg_index(b)) + *off])
        }
        Instr::IMov(Val::RegOffset(b, off), Val::Reg(s)) => {
            dynasm!(ops ; .arch x64 ; mov [Rq(reg_index(b)) + *off], Rq(reg_index(s)))
        }
        Instr::IAdd(Val::Reg(d), Val::Imm(n)) => {
            dynasm!(ops ; .arch x64 ; add Rq(reg_index(d)), *n)
        }
        Instr::IAdd(Val::Reg(d), Val::RegOffset(b, off)) => {
            dynasm!(ops ; .arch x64 ; add Rq(reg_index(d)), [Rq(reg_index(b)) + *off])
        }
        Instr::ISub(Val::Reg(d), Val::Imm(n)) => {
            dynasm!(ops ; .arch x64 ; sub Rq(reg_index(d)), *n)
        }
        Instr::ISub(Val::Reg(d), Val::RegOffset(b, off)) => {
            dynasm!(ops ; .arch x64 ; sub Rq(reg_index(d)), [Rq(reg_index(b)) + *off])
        }
        Instr::IMul(Val::Reg(d), Val::RegOffset(b, off)) => {
            dynasm!(ops ; .arch x64 ; imul Rq(reg_index(d)), [Rq(reg_index(b)) + *off])
        }
        _ => panic!("JIT: unsupported instruction form: {:?}", i),
    }
}

// Assembles `instrs` into executable memory and runs it. `globals` must already
// have room for every heap slot the code touches.
fn jit_run(instrs: &[Instr], globals: &mut Vec<i64>) -> i64 {
    let mut ops = dynasmrt::x64::Assembler::new().unwrap();
    let start = ops.offset();
    for i in instrs {
        emit(&mut ops, i);
    }
    dynasm!(ops ; .arch x64 ; ret);
    let buf = ops.finalize().unwrap();
    // SAFETY: the buffer holds a complete function following the C calling
    // convention, and `buf` outlives the call.
    let code: extern "C" fn(*mut i64) -> i64 = unsafe { mem::transmute(buf.ptr(start)) };
    code(globals.as_mut_ptr())
}

// Evaluates one line. Returns the value to print, or None for `define`.
// State is only modified after compilation succeeds, so a line that fails to
// parse or compile (these panic) leaves the session untouched.
fn eval_line(line: &str, globals: &mut Vec<i64>, env: &mut HashMap<String, Val>) -> Option<i64> {
    let sexp = parse(line).unwrap_or_else(|e| panic!("Invalid program: {}", e));
    match parse_repl(&sexp) {
        Repl::Eval(e) => Some(jit_run(&compile_to_instrs(&e, 1, env), globals)),
        Repl::Define(name, e) => {
            // Redefining reuses the old heap slot; a new name gets the next one.
            let existing = env.get(&name).cloned();
            let slot = existing
                .clone()
                .unwrap_or_else(|| Val::RegOffset(Reg::RDI, 8 * globals.len() as i32));
            // The right-hand side is compiled before `name` is bound, so
            // `(define x (+ x 1))` sees the old x (or is an unbound-variable error).
            let mut instrs = compile_to_instrs(&e, 1, env);
            instrs.push(Instr::IMov(slot.clone(), Val::Reg(Reg::RAX)));
            if existing.is_none() {
                globals.push(0);
            }
            jit_run(&instrs, globals);
            env.insert(name, slot);
            None
        }
    }
}

fn run_repl() {
    // Report errors as a single line instead of Rust's panic banner + backtrace.
    panic::set_hook(Box::new(|info| {
        let payload = info.payload();
        let msg = match payload.downcast_ref::<String>() {
            Some(s) => s.as_str(),
            None => payload.downcast_ref::<&str>().copied().unwrap_or("unknown error"),
        };
        eprintln!("error: {}", msg);
    }));

    let mut globals: Vec<i64> = Vec::new();
    let mut env: HashMap<String, Val> = HashMap::new();
    let stdin = io::stdin();
    loop {
        print!("> ");
        io::stdout().flush().unwrap();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line).unwrap() == 0 {
            println!(); // EOF (Ctrl-D): leave the shell prompt on a fresh line
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let result = panic::catch_unwind(AssertUnwindSafe(|| eval_line(&line, &mut globals, &mut env)));
        if let Ok(Some(value)) = result {
            println!("{}", value);
        }
    }
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = env::args().collect();

    if args.get(1).map(String::as_str) == Some("-i") {
        run_repl();
        return Ok(());
    }

    let in_name = &args[1];
    let out_name = &args[2];

    let mut in_file = File::open(in_name)?;
    let mut in_contents = String::new();
    in_file.read_to_string(&mut in_contents)?;

    let sexp = parse(&in_contents).unwrap_or_else(|e| panic!("Invalid program: {}", e));
    let result = compile(&parse_expr(&sexp));

    let asm_program = format!(
        "
section .text
global our_code_starts_here
our_code_starts_here:
  {}
  ret
",
        result
    );

    let mut out_file = File::create(out_name)?;
    out_file.write_all(asm_program.as_bytes())?;

    Ok(())
}
