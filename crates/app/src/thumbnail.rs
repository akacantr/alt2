use super::*;

pub(super) async fn fetch_thumbnail(url: &str) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let url = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Küçük resim bağlantısı HTTP(S) değil".into());
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent("alt2/0.1")
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "Sunucu küçük resmi döndürmedi: {}",
            response.status()
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_THUMBNAIL_BYTES as u64)
    {
        return Err("Küçük resim boyutu sınırı aşıyor".into());
    }
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    if bytes.len() > MAX_THUMBNAIL_BYTES {
        return Err("Küçük resim boyutu sınırı aşıyor".into());
    }

    tokio::task::spawn_blocking(move || decode_thumbnail(bytes.to_vec()))
        .await
        .map_err(|error| error.to_string())?
}

pub(super) fn decode_thumbnail(bytes: Vec<u8>) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let reader = image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|error| error.to_string())?;
    if width == 0
        || height == 0
        || width > MAX_THUMBNAIL_DIMENSION
        || height > MAX_THUMBNAIL_DIMENSION
    {
        return Err("Küçük resim boyutları desteklenmiyor".into());
    }

    let thumbnail = image::load_from_memory(&bytes)
        .map_err(|error| error.to_string())?
        .thumbnail(160, 90)
        .to_rgba8();
    Ok(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        thumbnail.as_raw(),
        thumbnail.width(),
        thumbnail.height(),
    ))
}
