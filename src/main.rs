use anyhow::{Context, Result};
use clap::Parser;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::{thread, time::Duration};
use zip::ZipArchive;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// PDF files to convert to Markdown
    #[arg(required = true)]
    files: Vec<PathBuf>,
}

#[derive(Serialize)]
struct FileRequest {
    name: String,
}

#[derive(Serialize)]
struct BatchRequest {
    files: Vec<FileRequest>,
    model_version: String,
}

#[derive(Deserialize, Debug)]
struct BatchResponseData {
    batch_id: String,
    file_urls: Vec<String>,
}

#[derive(Deserialize, Debug)]
struct BatchResponse {
    code: i32,
    msg: String,
    data: BatchResponseData,
}

#[allow(dead_code)]
#[derive(Deserialize, Debug)]
struct ExtractResult {
    file_name: String,
    state: String,
    full_zip_url: Option<String>,
}

#[allow(dead_code)]
#[derive(Deserialize, Debug)]
struct ExtractResultsData {
    batch_id: String,
    extract_result: Vec<ExtractResult>,
}

#[derive(Deserialize, Debug)]
struct ExtractResultsResponse {
    code: i32,
    msg: String,
    data: ExtractResultsData,
}

fn process_file(client: &Client, api_key: &str, file_path: &Path) -> Result<()> {
    println!("Processing: {}", file_path.display());
    
    // 1. Request Upload URL
    let file_name = file_path.file_name()
        .context("Invalid file path")?
        .to_string_lossy()
        .to_string();

    let batch_req = BatchRequest {
        files: vec![FileRequest { name: file_name.clone() }],
        model_version: "vlm".to_string(),
    };

    let res: BatchResponse = client.post("https://mineru.net/api/v4/file-urls/batch")
        .bearer_auth(api_key)
        .json(&batch_req)
        .send()
        .context("Failed to request upload URL")?
        .json()
        .context("Failed to parse batch response")?;

    if res.code != 0 {
        anyhow::bail!("API error: {}", res.msg);
    }

    let batch_id = res.data.batch_id;
    let upload_url = res.data.file_urls.into_iter().next().context("No upload URL returned")?;

    // 2. Upload the File
    println!("Uploading...");
    let mut file = File::open(file_path).context("Failed to open PDF file")?;
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer)?;

    let upload_res = client.put(&upload_url)
        .body(buffer)
        .send()
        .context("Failed to upload file")?;

    if !upload_res.status().is_success() {
        anyhow::bail!("Failed to upload file: HTTP {}", upload_res.status());
    }

    // 3. Poll for Task Completion
    println!("Waiting for extraction to complete...");
    let extract_url = format!("https://mineru.net/api/v4/extract-results/batch/{}", batch_id);
    let mut zip_url = String::new();

    loop {
        let status_res: ExtractResultsResponse = client.get(&extract_url)
            .bearer_auth(api_key)
            .send()
            .context("Failed to fetch task status")?
            .json()
            .context("Failed to parse status response")?;

        if status_res.code != 0 {
            anyhow::bail!("API error: {}", status_res.msg);
        }

        let result = status_res.data.extract_result.into_iter().next().context("No extraction result")?;

        match result.state.as_str() {
            "done" => {
                zip_url = result.full_zip_url.context("No full_zip_url in done state")?;
                break;
            }
            "failed" => {
                anyhow::bail!("Extraction failed for file {}", file_name);
            }
            "pending" | "running" => {
                thread::sleep(Duration::from_secs(5));
            }
            other => {
                println!("Unknown state: {}", other);
                thread::sleep(Duration::from_secs(5));
            }
        }
    }

    // 4. Download and Extract Zip
    println!("Downloading results...");
    let zip_res = client.get(&zip_url)
        .send()
        .context("Failed to download zip")?;

    if !zip_res.status().is_success() {
        anyhow::bail!("Failed to download zip: HTTP {}", zip_res.status());
    }

    let zip_bytes = zip_res.bytes()?;
    
    // Save to temp file
    let mut temp_zip = tempfile::NamedTempFile::new()?;
    temp_zip.write_all(&zip_bytes)?;
    
    println!("Extracting...");
    let file = File::open(temp_zip.path())?;
    let mut archive = ZipArchive::new(file)?;

    // Determine output directory based on original file's parent
    let parent = file_path.parent().unwrap_or(Path::new(""));
    let stem = file_path.file_stem().unwrap_or_default().to_string_lossy();
    let out_dir = parent.join(format!("{}_output", stem));
    std::fs::create_dir_all(&out_dir)?;

    let mut md_path = None;

    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let enclosed_name = match file.enclosed_name() {
            Some(path) => path.to_owned(),
            None => continue,
        };

        if (*file.name()).ends_with('/') {
            let dir_path = out_dir.join(&enclosed_name);
            std::fs::create_dir_all(&dir_path)?;
        } else {
            let is_md = enclosed_name.extension().is_some_and(|ext| ext == "md");
            let outpath = if is_md {
                let path = parent.join(format!("{}.md", stem));
                md_path = Some(path.clone());
                path
            } else {
                out_dir.join(&enclosed_name)
            };

            if let Some(p) = outpath.parent() {
                if !p.exists() {
                    std::fs::create_dir_all(p)?;
                }
            }

            if is_md {
                let mut content = String::new();
                if file.read_to_string(&mut content).is_ok() {
                    let replaced_content = content.replace("images/", &format!("{}_output/images/", stem));
                    let mut outfile = File::create(&outpath)?;
                    outfile.write_all(replaced_content.as_bytes())?;
                } else {
                    let mut outfile = File::create(&outpath)?;
                    std::io::copy(&mut file, &mut outfile)?;
                }
            } else {
                let mut outfile = File::create(&outpath)?;
                std::io::copy(&mut file, &mut outfile)?;
            }
        }
    }

    if let Some(path) = md_path {
        println!("Success! Markdown saved to {} (assets in {})", path.display(), out_dir.display());
    } else {
        println!("Success! Extracted to {}", out_dir.display());
    }
    Ok(())
}

fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    
    let args = Args::parse();
    
    let api_key = std::env::var("MINERU_KEY")
        .context("MINERU_KEY not found in environment or .env file")?;

    let client = Client::builder()
        .timeout(Duration::from_secs(300))
        .build()?;

    for file_path in args.files {
        if let Err(e) = process_file(&client, &api_key, &file_path) {
            eprintln!("Error processing {}: {:?}", file_path.display(), e);
        }
    }

    Ok(())
}
