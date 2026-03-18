# Agent Instructions

## Project Context
- **Name**: ocr-skills
- **Language**: Rust (Edition 2024)
- **Purpose**: A CLI tool that converts a list of PDF files to Markdown using the MinerU API (`https://mineru.net`).
- **Dependencies**: `reqwest`, `clap`, `serde`, `zip`, `anyhow`, `tempfile`, `dotenvy`.

## Core Features
- Extracts PDF layouts into Markdown format.
- Automatically handles the 3-step MinerU API process (Request URL -> Upload -> Poll Task).
- Downloads and extracts the resulting `.zip` archive.
- Replaces image paths within the extracted `.md` to point to a local `*_output/images/` directory.
- Outputs the generated `.md` file alongside the original PDF.

## Development Commands
- **Build**: `cargo build`
- **Run**: `cargo run -- <path_to_pdf>` (e.g., `cargo run -- paper.pdf`)
- **Release Build**: `cargo build --release` (produces `./target/release/ocr-skills`)

## Guidelines for AI Agents
1. **API Keys**: NEVER commit or print the MinerU API key. The key should be loaded via `.env` using the `dotenvy` crate and `std::env::var("MINERU_KEY")`.
2. **Error Handling**: Use the `anyhow` crate for error propagation. Always add clear context to errors using `.context()`.
3. **Async vs Blocking**: The project currently uses `reqwest::blocking` and standard `std::thread::sleep` for polling. If transitioning to async, ensure the entire tool is properly ported using `tokio`.
4. **Environment**: A `.venv` folder exists for Python tools, but it is not part of the Rust compilation process.
5. **Code Style**: Strictly adhere to idiomatic Rust patterns. Run `cargo fmt` and `cargo clippy` to ensure consistency.

## Environment Setup
Ensure a `.env` file is present in the root directory with the following variable:
```env
MINERU_KEY=your_api_token_here
```
