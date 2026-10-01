# Boa

A small compiler, written in Rust, for **Boa**: a language of integers, `let`
bindings, and arithmetic. It compiles to x86-64 assembly (NASM syntax), and also
ships with an interactive REPL that JIT-compiles straight to machine code.

Built for CMU 17-363, Homework 1. The assignment is based on materials by
Joe Gibbs Politz (UCSD).

```
$ cargo run -- -i
> (let ((x 5)) (+ x 10))
15
> (define x 47)
> (+ x 4)
51
```

## Requirements

- Rust (tested with 1.75; `Cargo.toml` declares 1.65 as the minimum)
- [NASM](https://www.nasm.us/), `make`, and a C-compatible linker toolchain
- x86-64 Linux, or macOS on Intel. The `Makefile` selects `macho64` on macOS, but
  I only tested on Linux. On Apple Silicon you will need the same `Makefile`
  changes as in hw0.

## Usage

### Compile a program (ahead of time)

```bash
cargo run -- tests/let_add1.snek tests/let_add1.s   # .snek -> assembly
make tests/let_add1.run                              # assemble + link with runtime/start.rs
./tests/let_add1.run                                 # prints 6
```

`make tests/<name>.s` and `make tests/<name>.run` do the same thing by name.
`make clean` removes generated files.

### Interactive REPL (JIT)

```bash
cargo run -- -i
```

Each line is parsed, compiled, assembled into executable memory with
[`dynasm`](https://censoredusername.github.io/dynasm-rs/language/index.html),
and run immediately. Press Ctrl-D to exit. A transcript of a real session is in
[`extra-credit.txt`](extra-credit.txt).

## The language

```
<expr> :=
  | <number>
  | <identifier>
  | (let (<binding> +) <expr>)
  | (add1 <expr>)
  | (sub1 <expr>)
  | (+ <expr> <expr>)
  | (- <expr> <expr>)
  | (* <expr> <expr>)

<binding> := (<identifier> <expr>)
```

A program evaluates to a single integer.

- **Numbers** must fit in an `i32`.
- **`let`** has one or more bindings, evaluated left to right. Each binding
  can see the ones before it, but not itself:
  `(let ((x 5) (y (+ x 1))) y)` is `6`, and
  `(let ((x 5)) (let ((x (+ x 1))) x))` is `6`.
- Inner bindings **shadow** outer ones, and the outer value is back once the
  inner `let` ends.
- Arithmetic is done in 64-bit registers, so results outside the `i32` range
  do not wrap (`(add1 2147483647)` prints `2147483648`). The spec allows any
  behavior here.

### Errors

The compiler stops with a non-zero exit code and a message on stderr:

| Problem | Message contains |
| --- | --- |
| Same name twice in one binding list | `Duplicate binding` |
| Use of a name that is not in scope | `Unbound variable identifier <name>` |
| Anything that doesn't match the grammar | `Invalid` |

`Invalid` covers wrong argument counts (`(+ 1 2 3)`), an empty binding list
(`(let () 5)`), a missing body, malformed bindings, reserved words used as names
(`let`, `add1`, `sub1`, `+`, `-`, `*`), numbers outside `i32`, floats, and
unbalanced or trailing input.

## How it works

```
source text --sexp--> S-expression --parse_expr--> Expr --compile_to_instrs--> Vec<Instr>
                                                                      |
                                      instr_to_str -> NASM text       |   emit -> machine code (REPL)
```

Everything is in [`src/main.rs`](src/main.rs).

- **Parser** (`parse_expr`, `parse_bind`): matches each list on
  `(operator, arguments)`, so every arity or shape mistake falls into one
  `Invalid` error.
- **Compiler** (`compile_to_instrs`): the result of every expression is left in
  `rax`. Variables live in stack slots at `[rsp - 8*n]`, tracked by an immutable
  `im::HashMap` mapping each name to its location, so leaving a scope needs no
  cleanup. Generated code never makes a call, so it uses the space below `rsp`
  directly.
- **Binary operators** compile the right operand first and stash it in a slot,
  then compile the left operand into `rax` and apply `op rax, [slot]`. Boa has
  no side effects, so the order is unobservable, and this makes subtraction
  work without a special case.

For `(let ((x 5)) (add1 x))` the compiler emits:

```asm
  mov rax, 5
  mov [rsp - 8], rax      ; x lives in slot 1
  mov rax, [rsp - 8]
  add rax, 1
  ret
```

### The REPL and `define`

`(define x <expr>)` is a REPL-only top-level form; it is not part of `Expr`,
since it makes no sense inside an expression.

- Defined variables live in a heap `Vec<i64>`. Generated code receives a pointer
  to it in `rdi` (the first C argument) and reads or writes `[rdi + 8*k]`.
- The compiler's environment maps names to a location (`Val`), so `let`
  variables (stack) and defined variables (heap) go through the same code path.
- Redefining a name reuses its heap slot. `(define x (+ x 1))` sees the old `x`.
- A local `let` can shadow a defined variable without changing it.
- Errors print a single `error: ...` line and the session continues. State only
  changes after compilation succeeds, so a failed line leaves nothing behind.

## Tests

```bash
cargo test -- --test-threads 1
```

`--test-threads 1` is required because the tests share files on disk.

There are 85 tests in [`tests/`](tests): 46 that check program output and 39 that
check error messages. Each is a `.snek` file listed in
[`tests/all_tests.rs`](tests/all_tests.rs). They cover:

- every operator, negative numbers, and both `i32` limits
- non-commutative `-` with nested operands on both sides
- shadowing and scope exit, `let` in every `<expr>` position, and
  names that resemble keywords (`add1x`)
- a 40-binding `let`, which goes past the 128-byte red zone
- each error class, including every malformed-syntax shape above

## Project layout

```
src/main.rs        parser, compiler, assembly rendering, and the REPL/JIT
runtime/start.rs   Rust entry point that calls our_code_starts_here and prints the result
tests/             .snek programs, all_tests.rs, and the test harness in tests/infra/
Makefile           assemble and link a compiled program
extra-credit.txt   transcript of the JIT REPL
```

## Limitations

- Identifier characters are not validated beyond rejecting reserved words
  (the assignment says to assume identifiers are well-formed).
- Stack slots rely on the x86-64 red zone convention and the absence of calls.
  This will need a real stack frame once functions are added.
- REPL input is one expression per line.
- The JIT emits x86-64 only and assumes the System V calling convention.
