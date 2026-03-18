use anyhow::{Context, Result};
use clap::Parser;
use indicatif::{ProgressBar, ProgressStyle};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use zip::ZipArchive;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// PDF files to convert to Markdown
    #[arg(required = true)]
    files: Vec<PathBuf>,

    /// Output directory (defaults to same directory as input file)
    #[arg(short, long)]
    output_dir: Option<PathBuf>,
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

const MAX_POLL_DURATION: Duration = Duration::from_secs(600);
const INITIAL_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_POLL_INTERVAL: Duration = Duration::from_secs(30);

async fn process_file(client: &Client, api_key: &str, file_path: &Path, output_dir: Option<&Path>) -> Result<()> {
    println!("Processing: {}", file_path.display());

    // 1. Request Upload URL
    let file_name = file_path
        .file_name()
        .context("Invalid file path")?
        .to_string_lossy()
        .to_string();

    let batch_req = BatchRequest {
        files: vec![FileRequest {
            name: file_name.clone(),
        }],
        model_version: "vlm".to_string(),
    };

    let res: BatchResponse = client
        .post("https://mineru.net/api/v4/file-urls/batch")
        .bearer_auth(api_key)
        .json(&batch_req)
        .send()
        .await
        .context("Failed to request upload URL")?
        .json()
        .await
        .context("Failed to parse batch response")?;

    if res.code != 0 {
        anyhow::bail!("API error: {}", res.msg);
    }

    let batch_id = res.data.batch_id;
    let upload_url = res
        .data
        .file_urls
        .into_iter()
        .next()
        .context("No upload URL returned")?;

    // 2. Upload the File (streamed, not loaded entirely into memory)
    println!("Uploading...");
    let file = tokio::fs::File::open(file_path)
        .await
        .context("Failed to open PDF file")?;
    let stream = tokio_util::io::ReaderStream::new(file);
    let body = reqwest::Body::wrap_stream(stream);

    let upload_res = client
        .put(&upload_url)
        .body(body)
        .send()
        .await
        .context("Failed to upload file")?;

    if !upload_res.status().is_success() {
        anyhow::bail!("Failed to upload file: HTTP {}", upload_res.status());
    }

    // 3. Poll for Task Completion with exponential backoff and timeout
    let spinner = ProgressBar::new_spinner();
    spinner.set_style(
        ProgressStyle::default_spinner()
            .template("{spinner:.cyan} {msg}")
            .unwrap(),
    );
    spinner.set_message("Waiting for extraction to complete...");
    spinner.enable_steady_tick(Duration::from_millis(120));

    let extract_url = format!(
        "https://mineru.net/api/v4/extract-results/batch/{}",
        batch_id
    );
    let zip_url;
    let mut poll_interval = INITIAL_POLL_INTERVAL;
    let poll_start = std::time::Instant::now();

    loop {
        if poll_start.elapsed() > MAX_POLL_DURATION {
            spinner.finish_and_clear();
            anyhow::bail!(
                "Extraction timed out after {} seconds",
                MAX_POLL_DURATION.as_secs()
            );
        }

        let status_res: ExtractResultsResponse = client
            .get(&extract_url)
            .bearer_auth(api_key)
            .send()
            .await
            .context("Failed to fetch task status")?
            .json()
            .await
            .context("Failed to parse status response")?;

        if status_res.code != 0 {
            spinner.finish_and_clear();
            anyhow::bail!("API error: {}", status_res.msg);
        }

        let result = status_res
            .data
            .extract_result
            .into_iter()
            .next()
            .context("No extraction result")?;

        match result.state.as_str() {
            "done" => {
                zip_url = result.full_zip_url.context("No full_zip_url in done state")?;
                spinner.finish_with_message("Extraction complete!");
                break;
            }
            "failed" => {
                spinner.finish_and_clear();
                anyhow::bail!("Extraction failed for file {}", file_name);
            }
            state @ ("pending" | "running") => {
                spinner.set_message(format!("Status: {}... (polling every {}s)", state, poll_interval.as_secs()));
            }
            other => {
                spinner.set_message(format!("Unknown state: {} (polling every {}s)", other, poll_interval.as_secs()));
            }
        }

        tokio::time::sleep(poll_interval).await;
        poll_interval = (poll_interval * 2).min(MAX_POLL_INTERVAL);
    }

    // 4. Download and Extract Zip
    println!("Downloading results...");
    let zip_res = client
        .get(&zip_url)
        .send()
        .await
        .context("Failed to download zip")?;

    if !zip_res.status().is_success() {
        anyhow::bail!("Failed to download zip: HTTP {}", zip_res.status());
    }

    let zip_bytes = zip_res.bytes().await?;

    // Save to temp file
    let temp_zip = tempfile::NamedTempFile::new()?;
    {
        let mut temp_file = tokio::fs::File::from_std(temp_zip.as_file().try_clone()?);
        temp_file.write_all(&zip_bytes).await?;
        temp_file.flush().await?;
    }

    println!("Extracting...");
    let parent = output_dir
        .or_else(|| file_path.parent())
        .unwrap_or(Path::new(""));
    let stem = file_path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let out_dir = parent.join(format!("{}_output", stem));
    std::fs::create_dir_all(&out_dir)?;

    // ZIP extraction is CPU-bound, run in blocking task
    let md_path = {
        let temp_path = temp_zip.path().to_owned();
        let out_dir = out_dir.clone();
        let parent = parent.to_owned();
        let stem = stem.to_string();

        tokio::task::spawn_blocking(move || -> Result<Option<PathBuf>> {
            let file = std::fs::File::open(&temp_path)?;
            let mut archive = ZipArchive::new(file)?;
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
                            let replaced_content =
                                content.replace("images/", &format!("{}_output/images/", stem));
                            std::fs::write(&outpath, replaced_content.as_bytes())?;
                        } else {
                            let mut outfile = std::fs::File::create(&outpath)?;
                            std::io::copy(&mut file, &mut outfile)?;
                        }
                    } else {
                        let mut outfile = std::fs::File::create(&outpath)?;
                        std::io::copy(&mut file, &mut outfile)?;
                    }
                }
            }

            Ok(md_path)
        })
        .await??
    };

    if let Some(path) = md_path {
        println!(
            "Success! Markdown saved to {} (assets in {})",
            path.display(),
            out_dir.display()
        );
    } else {
        println!("Success! Extracted to {}", out_dir.display());
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();

    let args = Args::parse();

    let api_key = std::env::var("MINERU_KEY")
        .context("MINERU_KEY not found in environment or .env file")?;

    let client = Client::builder()
        .timeout(Duration::from_secs(300))
        .build()?;

    let output_dir = args.output_dir.as_deref();

    if args.files.len() == 1 {
        // Single file: process directly
        if let Err(e) = process_file(&client, &api_key, &args.files[0], output_dir).await {
            eprintln!("Error processing {}: {:?}", args.files[0].display(), e);
        }
    } else {
        // Multiple files: process concurrently
        let mut tasks = tokio::task::JoinSet::new();
        for file_path in args.files {
            let client = client.clone();
            let api_key = api_key.clone();
            let output_dir = output_dir.map(|p| p.to_owned());
            tasks.spawn(async move {
                let result =
                    process_file(&client, &api_key, &file_path, output_dir.as_deref()).await;
                (file_path, result)
            });
        }

        while let Some(res) = tasks.join_next().await {
            match res {
                Ok((path, Err(e))) => {
                    eprintln!("Error processing {}: {:?}", path.display(), e);
                }
                Err(e) => {
                    eprintln!("Task join error: {:?}", e);
                }
                _ => {}
            }
        }
    }

    Ok(())
}
