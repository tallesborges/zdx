//! Imagine command handler.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use zdx_engine::config;
use zdx_engine::providers::alibaba::{
    AlibabaImageClient, AlibabaImageGenerationOptions, AlibabaImageInput,
};
use zdx_engine::providers::gemini::{
    GeminiClient, GeminiConfig, GeminiImageGenerationOptions, ImageUsage, SourceImage,
};
use zdx_engine::providers::openai::{
    OpenAIImageFormat, OpenAIImageInput, OpenAIImagesClient, OpenAIImagesRequest,
    OpenAIImagesResponse,
};
use zdx_engine::providers::{ProviderKind, ProviderSelection, resolve_provider};
use zdx_engine::tools::{mime_type_for_extension, normalize_input_path};

const DEFAULT_IMAGINE_MODEL: &str = "gemini:gemini-nano-banana-3";
/// The only model name the Codex subscription Images endpoint was probed with.
/// It is a backend alias: the response does not say which image model ran.
const CODEX_IMAGE_MODEL: &str = "gpt-image-2";
const CODEX_IMAGE_NOTICE: &str = "warning: OpenAI Codex subscription image generation is server-managed. zdx sends the model alias gpt-image-2 with automatic size and quality; the backend picks the image engine and does not report which model ran. Use 'openai:gpt-image-2.6-flare' or 'openai:gpt-image-2.6-sunburst' with an API key for explicit model selection, size, and the newer controls.";

pub struct ImagineRunOptions<'a> {
    pub root: &'a Path,
    pub prompt: &'a str,
    pub out: Option<&'a str>,
    pub model_override: Option<&'a str>,
    pub aspect: Option<&'a str>,
    pub size: Option<&'a str>,
    pub source: &'a [String],
    /// Images API settings; `openai:` only.
    pub format: Option<&'a str>,
    pub quality: Option<&'a str>,
    pub complexity: Option<&'a str>,
    pub frames: Option<u32>,
    pub frame_ms: Option<u32>,
    pub markup: Option<&'a str>,
    pub config: &'a config::Config,
}

impl ImagineRunOptions<'_> {
    fn images_api_flags(&self) -> Vec<&'static str> {
        [
            ("--format", self.format.is_some()),
            ("--quality", self.quality.is_some()),
            ("--complexity", self.complexity.is_some()),
            ("--frames", self.frames.is_some()),
            ("--frame-ms", self.frame_ms.is_some()),
            ("--markup", self.markup.is_some()),
        ]
        .into_iter()
        .filter_map(|(flag, set)| set.then_some(flag))
        .collect()
    }
}

pub async fn run(options: ImagineRunOptions<'_>) -> Result<()> {
    let model_input = options.model_override.unwrap_or(DEFAULT_IMAGINE_MODEL);
    zdx_engine::models::reject_removed_fast_modifier(model_input).map_err(anyhow::Error::msg)?;
    let provider_selection = resolve_provider(model_input);

    let images_api_flags = options.images_api_flags();
    if provider_selection.kind != ProviderKind::OpenAI && !images_api_flags.is_empty() {
        bail!(
            "These flags only work with OpenAI Images API models ('openai:gpt-image-2.6-flare' or 'openai:gpt-image-2.6-sunburst'): {}",
            images_api_flags.join(", ")
        );
    }

    let response = match provider_selection.kind {
        ProviderKind::Gemini => generate_gemini_images(&provider_selection.model, &options).await?,
        ProviderKind::OpenAI => generate_openai_images(&provider_selection, &options).await?,
        ProviderKind::OpenAICodex => generate_codex_images(&provider_selection, &options).await?,
        ProviderKind::Alibaba => {
            generate_alibaba_images(&provider_selection.model, &options).await?
        }
        _ => bail!(
            "zdx imagine supports Gemini, OpenAI, OpenAI Codex, and Alibaba (Qwen-Image) image generation. Use 'gemini:', 'openai:gpt-image-2.6-flare', 'openai:gpt-image-2.6-sunburst', 'openai-codex:gpt-image-2', or 'alibaba:qwen-image-3.0-pro'"
        ),
    };

    if response.images.is_empty() {
        if let Some(text) = response.text_parts.first() {
            bail!("Model returned no images. Model text: {text}");
        }
        bail!("Model returned no images");
    }

    // Thinking image models can emit many billable image parts in a single
    // response. `zdx imagine` is a one-image command, so keep the first and say
    // plainly that the extras were still charged.
    if response.images.len() > 1 {
        eprintln!(
            "warning: model returned {} images for one request; keeping the first (all of them were billed)",
            response.images.len()
        );
    }
    if let Some(usage) = &response.usage_note {
        eprintln!("{usage}");
    }

    let image = &response.images[0];
    let default_dir = config::paths::artifact_root();
    let path = resolve_output_path(options.root, options.out, &default_dir, image);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create output directory '{}'", parent.display()))?;
    }
    fs::write(&path, &image.data)
        .with_context(|| format!("write image to '{}'", path.display()))?;
    println!("{}", path.display());

    Ok(())
}

async fn generate_gemini_images(
    model: &str,
    options: &ImagineRunOptions<'_>,
) -> Result<GenerateImageResponse> {
    let gemini_config = GeminiConfig::from_env(
        model.to_string(),
        None,
        options.config.providers.gemini.effective_base_url(),
        options.config.providers.gemini.effective_api_key(),
        None,
    )?;

    let source_images = load_source_images(options.source)?
        .into_iter()
        .map(|image| SourceImage {
            mime_type: image.mime_type,
            data: image.data,
        })
        .collect();

    let client = GeminiClient::new(gemini_config);
    let response = client
        .generate_images(
            options.prompt,
            &GeminiImageGenerationOptions {
                aspect_ratio: options.aspect.map(std::string::ToString::to_string),
                image_size: options.size.map(std::string::ToString::to_string),
                source_images,
            },
        )
        .await
        .context("generate image")?;

    Ok(GenerateImageResponse {
        images: response
            .images
            .into_iter()
            .map(|image| GeneratedImage {
                mime_type: image.mime_type,
                data: image.data,
            })
            .collect(),
        text_parts: response.text_parts,
        usage_note: response.usage.as_ref().map(format_gemini_usage),
    })
}

/// Gemini bills IMAGE candidate tokens at a much higher rate than text output,
/// so surface the split instead of a single opaque total.
fn format_gemini_usage(usage: &ImageUsage) -> String {
    format!(
        "tokens: prompt {}, output {} (image {}, thinking {}), total {}",
        usage.prompt_tokens,
        usage.candidates_tokens,
        usage.image_tokens,
        usage.thoughts_tokens,
        usage.total_tokens
    )
}

async fn generate_alibaba_images(
    model: &str,
    options: &ImagineRunOptions<'_>,
) -> Result<GenerateImageResponse> {
    if options.aspect.is_some() {
        bail!("Alibaba (Qwen-Image) does not support --aspect; use --size WIDTHxHEIGHT instead");
    }

    let source_images: Vec<AlibabaImageInput> = load_source_images(options.source)?
        .into_iter()
        .map(|image| AlibabaImageInput {
            mime_type: image.mime_type,
            data: image.data,
        })
        .collect();
    if source_images.len() > 3 {
        bail!("Alibaba image editing supports at most 3 source images");
    }

    let size = options.size.map(alibaba_image_size).transpose()?;

    let client = AlibabaImageClient::from_env(
        model.to_string(),
        options.config.providers.alibaba.effective_api_key(),
    )?;
    let response = client
        .generate_images(
            options.prompt,
            &AlibabaImageGenerationOptions {
                size,
                n: None,
                source_images,
                negative_prompt: None,
                prompt_extend: None,
            },
        )
        .await
        .context("generate image with Alibaba (Qwen-Image)")?;

    Ok(GenerateImageResponse {
        images: response
            .images
            .into_iter()
            .map(|image| GeneratedImage {
                mime_type: image.mime_type,
                data: image.data,
            })
            .collect(),
        text_parts: response.text_parts,
        usage_note: None,
    })
}

fn alibaba_image_size(size: &str) -> Result<String> {
    // The CLI validates `--size` to these tokens; map them to DashScope `W*H`.
    match size {
        "512px" => Ok("512*512".to_string()),
        "1K" => Ok("1024*1024".to_string()),
        "2K" => Ok("2048*2048".to_string()),
        "4K" | "8K" => {
            bail!("Alibaba (Qwen-Image) does not support --size {size}; use 1K or 2K")
        }
        _ => bail!("unsupported Alibaba image size: {size}"),
    }
}

async fn generate_codex_images(
    selection: &ProviderSelection,
    options: &ImagineRunOptions<'_>,
) -> Result<GenerateImageResponse> {
    validate_codex_image_options(selection, options)?;
    eprintln!("{CODEX_IMAGE_NOTICE}");
    let request = OpenAIImagesRequest {
        size: Some("auto".to_string()),
        quality: Some("auto".to_string()),
        background: Some("opaque".to_string()),
        source_images: load_openai_images(options.source)?,
        ..Default::default()
    };
    let response =
        OpenAIImagesClient::codex(CODEX_IMAGE_MODEL.to_string(), selection.account.clone())
            .generate(options.prompt, &request)
            .await
            .context("generate image with OpenAI Codex")?;
    Ok(openai_image_response(response))
}

/// The Codex Images endpoint is verified only for the probed baseline (alias
/// model, automatic size and quality). Reject settings it was never shown to honor.
fn validate_codex_image_options(
    selection: &ProviderSelection,
    options: &ImagineRunOptions<'_>,
) -> Result<()> {
    if !selection.model.eq_ignore_ascii_case(CODEX_IMAGE_MODEL) {
        bail!(
            "OpenAI Codex image generation accepts only 'openai-codex:{CODEX_IMAGE_MODEL}'; the subscription backend picks the image model. Use 'openai:{}' with an API key to select a model",
            selection.model
        );
    }
    if selection.thinking.is_some() {
        bail!("OpenAI Codex image generation takes no @thinking modifier");
    }
    if options.aspect.is_some() || options.size.is_some() {
        bail!(
            "OpenAI Codex image generation picks its own size; omit --aspect and --size, or use an 'openai:' model with an API key"
        );
    }
    Ok(())
}

async fn generate_openai_images(
    selection: &ProviderSelection,
    options: &ImagineRunOptions<'_>,
) -> Result<GenerateImageResponse> {
    if options.aspect.is_some() {
        bail!("OpenAI image generation does not support --aspect; use --size instead");
    }
    if selection.thinking.is_some() {
        bail!(
            "OpenAI Images API models take no @thinking modifier; use --complexity and --quality instead"
        );
    }

    let markup = options
        .markup
        .map(load_image)
        .transpose()?
        .map(OpenAIImageInput::from);
    let request = OpenAIImagesRequest {
        size: options.size.map(openai_image_size).transpose()?,
        quality: options.quality.map(str::to_owned),
        complexity: options.complexity.map(str::to_owned),
        output_format: options
            .format
            .map(|format| {
                OpenAIImageFormat::parse(format)
                    .with_context(|| format!("unsupported OpenAI image format: {format}"))
            })
            .transpose()?,
        frame_count: options.frames,
        frame_duration_ms: options.frame_ms,
        source_images: load_openai_images(options.source)?,
        markup,
        ..Default::default()
    };

    let client = OpenAIImagesClient::from_env(
        selection.model.clone(),
        options.config.providers.openai.effective_base_url(),
        options.config.providers.openai.effective_api_key(),
    )?;
    let response = client
        .generate(options.prompt, &request)
        .await
        .context("generate image with OpenAI")?;
    if let Some(requested) = request.output_format
        && let Some(image) = response.images.first()
        && image.mime_type != requested.mime_type()
    {
        eprintln!(
            "warning: requested --format {} but the API returned {} bytes; saving them as {}",
            requested.as_str(),
            image.mime_type,
            image.mime_type
        );
    }
    Ok(openai_image_response(response))
}

fn load_openai_images(source: &[String]) -> Result<Vec<OpenAIImageInput>> {
    Ok(load_source_images(source)?
        .into_iter()
        .map(OpenAIImageInput::from)
        .collect())
}

impl From<LoadedSourceImage> for OpenAIImageInput {
    fn from(image: LoadedSourceImage) -> Self {
        Self {
            mime_type: image.mime_type,
            data: image.data,
        }
    }
}

fn openai_image_response(response: OpenAIImagesResponse) -> GenerateImageResponse {
    let usage_note = format_openai_usage(&response);
    GenerateImageResponse {
        images: response
            .images
            .into_iter()
            .map(|image| GeneratedImage {
                mime_type: image.mime_type,
                data: image.data,
            })
            .collect(),
        text_parts: Vec::new(),
        usage_note,
    }
}

fn format_openai_usage(response: &OpenAIImagesResponse) -> Option<String> {
    let image = response.usage.as_ref().map(|usage| {
        format!(
            "tokens: input {}, output {}, total {}",
            usage.input_tokens, usage.output_tokens, usage.total_tokens
        )
    });
    let svg = response.svg_usage.as_ref().map(|usage| {
        format!(
            "svg author {}: input {}, output {} (reasoning {})",
            usage.model, usage.input_tokens, usage.output_tokens, usage.reasoning_tokens
        )
    });
    match (image, svg) {
        (Some(image), Some(svg)) => Some(format!("{image}; {svg}")),
        (image, svg) => image.or(svg),
    }
}

#[derive(Debug, Clone)]
struct LoadedSourceImage {
    mime_type: String,
    data: Vec<u8>,
}

fn load_source_images(source: &[String]) -> Result<Vec<LoadedSourceImage>> {
    source.iter().map(|path| load_image(path)).collect()
}

fn load_image(path_str: &str) -> Result<LoadedSourceImage> {
    let path = normalize_input_path(path_str);
    let mime_type = mime_type_for_extension(path_str)
        .context(format!("unsupported image format: {path_str}"))?;
    let data =
        fs::read(&path).with_context(|| format!("read source image '{}'", path.display()))?;
    Ok(LoadedSourceImage {
        mime_type: mime_type.to_string(),
        data,
    })
}

fn openai_image_size(size: &str) -> Result<String> {
    match size {
        "1K" => Ok("1024x1024".to_string()),
        "2K" => Ok("2048x2048".to_string()),
        "4K" => Ok("3840x2160".to_string()),
        "512px" | "8K" => bail!("OpenAI image generation does not support --size {size}"),
        _ => bail!("unsupported OpenAI image size: {size}"),
    }
}

#[derive(Debug, Clone)]
struct GeneratedImage {
    mime_type: String,
    data: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
struct GenerateImageResponse {
    images: Vec<GeneratedImage>,
    text_parts: Vec<String>,
    /// Human-readable token accounting, when the provider reports it.
    usage_note: Option<String>,
}

fn resolve_output_path(
    root: &Path,
    out: Option<&str>,
    default_dir: &Path,
    image: &GeneratedImage,
) -> PathBuf {
    if let Some(path) = out
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
    {
        return if path.is_absolute() {
            path
        } else {
            root.join(path)
        };
    }

    let ts = Utc::now().format("%Y%m%d-%H%M%S");
    let ext = extension_for_mime_type(&image.mime_type).unwrap_or("bin");
    default_dir.join(format!("image-{ts}.{ext}"))
}

/// File extension for a generated image's MIME type.
fn extension_for_mime_type(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/svg+xml" => Some("svg"),
        _ => None,
    }
}
