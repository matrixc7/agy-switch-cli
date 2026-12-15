use super::aggregate::InternalCallRecord;
use super::sqlite::GenerationEvent;
use super::*;

#[derive(Debug, Clone, Copy)]
pub(super) enum WireValue<'a> {
    Varint(u64),
    Fixed,
    Bytes(&'a [u8]),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WireError;

pub(super) fn decode_varint(bytes: &[u8], offset: usize) -> Result<(u64, usize), WireError> {
    if offset >= bytes.len() {
        return Err(WireError);
    }
    let mut value = 0_u64;
    for byte_index in 0..10 {
        let pos = offset.checked_add(byte_index).ok_or(WireError)?;
        let byte = *bytes.get(pos).ok_or(WireError)?;
        let payload = u64::from(byte & 0x7f);
        if byte_index == 9 && payload > 1 {
            return Err(WireError);
        }
        value |= payload << (byte_index * 7);
        if byte & 0x80 == 0 {
            return Ok((value, pos + 1));
        }
    }
    Err(WireError)
}

pub(super) fn visit_wire_fields<'a, F>(bytes: &'a [u8], mut on_field: F) -> Result<(), WireError>
where
    F: FnMut(u32, WireValue<'a>) -> Result<(), WireError>,
{
    let mut offset = 0;
    while offset < bytes.len() {
        let (tag, tag_end) = decode_varint(bytes, offset)?;
        let raw_number = tag >> 3;
        if raw_number == 0 {
            return Err(WireError);
        }
        let number = u32::try_from(raw_number).map_err(|_| WireError)?;
        match tag & 0x7 {
            0 => {
                let (value, value_end) = decode_varint(bytes, tag_end)?;
                on_field(number, WireValue::Varint(value))?;
                offset = value_end;
            }
            1 | 5 => {
                let width = if tag & 0x7 == 1 { 8 } else { 4 };
                let end = tag_end.checked_add(width).ok_or(WireError)?;
                if end > bytes.len() {
                    return Err(WireError);
                }
                on_field(number, WireValue::Fixed)?;
                offset = end;
            }
            2 => {
                let (length, length_end) = decode_varint(bytes, tag_end)?;
                let length = usize::try_from(length).map_err(|_| WireError)?;
                let end = length_end.checked_add(length).ok_or(WireError)?;
                if end > bytes.len() {
                    return Err(WireError);
                }
                on_field(number, WireValue::Bytes(&bytes[length_end..end]))?;
                offset = end;
            }
            _ => return Err(WireError),
        }
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct ParsedDuration {
    pub(super) present: bool,
    pub(super) seconds: u64,
    pub(super) nanos: u64,
}

impl ParsedDuration {
    pub(super) fn parse_into(&mut self, bytes: &[u8]) -> Result<(), WireError> {
        self.present = true;
        visit_wire_fields(bytes, |num, val| match (num, val) {
            (1, WireValue::Varint(v)) => {
                self.seconds = v;
                Ok(())
            }
            (2, WireValue::Varint(v)) => {
                self.nanos = v;
                Ok(())
            }
            (1 | 2, _) => Err(WireError),
            _ => Ok(()),
        })
    }

    pub(super) fn as_positive_seconds(&self) -> Option<f64> {
        if !self.present || self.seconds > i64::MAX as u64 || self.nanos >= 1_000_000_000 {
            return None;
        }
        let value = self.seconds as f64 + self.nanos as f64 / 1_000_000_000.0;
        (value > 0.0 && value.is_finite()).then_some(value)
    }
}

#[derive(Default)]
pub(super) struct ParsedWrapped<'a> {
    pub(super) present: bool,
    pub(super) has_usage: bool,
    pub(super) sys_in: u64,
    pub(super) raw_in: u64,
    pub(super) out_tok: u64,
    pub(super) cached_tok: u64,
    pub(super) request_id: Option<&'a [u8]>,
    pub(super) embedded_ts: Option<u64>,
    pub(super) ttft: ParsedDuration,
    pub(super) streaming: ParsedDuration,
    pub(super) retries: Option<u64>,
    pub(super) model_id: Option<&'a str>,
    pub(super) label: Option<&'a str>,
}

pub(super) fn parse_timestamp_into(bytes: &[u8], out: &mut Option<u64>) -> Result<(), WireError> {
    visit_wire_fields(bytes, |num, val| match (num, val) {
        (1, WireValue::Varint(v)) => {
            *out = Some(v);
            Ok(())
        }
        (1, _) => Err(WireError),
        _ => Ok(()),
    })
}

pub(super) fn parse_wrapped_into<'a>(
    bytes: &'a [u8],
    out: &mut ParsedWrapped<'a>,
) -> Result<(), WireError> {
    out.present = true;
    visit_wire_fields(bytes, |num, val| match (num, val) {
        (4, WireValue::Bytes(slice)) => {
            out.has_usage = true;
            visit_wire_fields(slice, |u_num, u_val| match (u_num, u_val) {
                (1, WireValue::Varint(v)) => {
                    out.sys_in = v;
                    Ok(())
                }
                (2, WireValue::Varint(v)) => {
                    out.raw_in = v;
                    Ok(())
                }
                (3, WireValue::Varint(v)) => {
                    out.out_tok = v;
                    Ok(())
                }
                (5, WireValue::Varint(v)) => {
                    out.cached_tok = v;
                    Ok(())
                }
                (7, WireValue::Bytes(raw)) => {
                    if !raw.is_empty() && raw.len() <= 128 {
                        out.request_id = Some(raw);
                    }
                    Ok(())
                }
                (1 | 2 | 3 | 5, _) => Err(WireError),
                _ => Ok(()),
            })
        }
        (9, WireValue::Bytes(timing)) => {
            visit_wire_fields(timing, |t_num, t_val| match (t_num, t_val) {
                (4, WireValue::Bytes(ts_msg)) => parse_timestamp_into(ts_msg, &mut out.embedded_ts),
                (4, _) => Err(WireError),
                _ => Ok(()),
            })
        }
        (11, WireValue::Bytes(slice)) => out.ttft.parse_into(slice),
        (12, WireValue::Bytes(slice)) => out.streaming.parse_into(slice),
        (14, WireValue::Varint(v)) => {
            out.retries = Some(v);
            Ok(())
        }
        (19, WireValue::Bytes(raw)) => {
            out.model_id = Some(std::str::from_utf8(raw).map_err(|_| WireError)?);
            Ok(())
        }
        (21, WireValue::Bytes(raw)) => {
            out.label = Some(std::str::from_utf8(raw).map_err(|_| WireError)?);
            Ok(())
        }
        (4 | 9 | 11 | 12 | 14 | 19 | 21, _) => Err(WireError),
        _ => Ok(()),
    })
}

pub(super) struct ParsedOuterBlob<'a> {
    pub(super) turn_uuid: Option<&'a str>,
    pub(super) has_error: bool,
    pub(super) wrapped_valid: bool,
    pub(super) wrapped: ParsedWrapped<'a>,
}

pub(super) fn parse_outer_blob(blob: &[u8]) -> Result<ParsedOuterBlob<'_>, WireError> {
    let mut out = ParsedOuterBlob {
        turn_uuid: None,
        has_error: false,
        wrapped_valid: true,
        wrapped: ParsedWrapped::default(),
    };
    visit_wire_fields(blob, |num, val| match (num, val) {
        (1, WireValue::Bytes(slice)) => {
            if out.wrapped_valid && parse_wrapped_into(slice, &mut out.wrapped).is_err() {
                out.wrapped_valid = false;
            }
            Ok(())
        }
        (1, _) => {
            out.wrapped_valid = false;
            Ok(())
        }
        (4, WireValue::Bytes(raw)) => {
            if let Some(id) = parse_turn_uuid_bytes(raw) {
                out.turn_uuid = Some(id);
            }
            Ok(())
        }
        (5, WireValue::Bytes(raw)) => {
            let s = std::str::from_utf8(raw).map_err(|_| WireError)?;
            out.has_error = !s.trim().is_empty();
            Ok(())
        }
        (5, _) => Err(WireError),
        _ => Ok(()),
    })?;
    Ok(out)
}

pub(super) fn parse_turn_uuid_bytes(raw: &[u8]) -> Option<&str> {
    if raw.len() != 36 {
        return None;
    }
    let s = std::str::from_utf8(raw).ok()?;
    let ok = s.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 8 | 13 | 18 | 23) {
            b == b'-'
        } else {
            b.is_ascii_hexdigit()
        }
    });
    ok.then_some(s)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ModelNameClass {
    Absent,
    Valid(String),
    RejectedUntrusted,
}

fn is_safe_provider_model_slash(cleaned: &str) -> bool {
    let Some((provider, model)) = cleaned.split_once('/') else {
        return true;
    };
    if provider.is_empty() || model.is_empty() || model.contains('/') {
        return false;
    }
    let seg_ok = |seg: &str| {
        !seg.starts_with('.')
            && !seg.ends_with('.')
            && !seg.contains("..")
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    if !seg_ok(provider) || !seg_ok(model) {
        return false;
    }
    // Reject file-path-like alphabetic extensions (e.g. `fixtures/private.db`, `dir/key.json`)
    // while keeping version dots followed by digits (e.g. `cli-proxy-api/gemini-3.8-flash-high`).
    if let Some((_, ext)) = model.rsplit_once('.') {
        if !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphabetic()) {
            return false;
        }
    }
    true
}

/// Filter out control characters, arbitrary non-ASCII text, paths, emails, URLs, and credential
/// prefixes without maintaining a hardcoded public model-family dictionary (`M-8`).
/// Permits printable ASCII, middle dot (`·`), and single-slash `provider/model` identifiers.
pub(super) fn is_safe_model_name(cleaned: &str) -> bool {
    if cleaned.is_empty()
        || cleaned.len() > MAX_MODEL_NAME_BYTES
        || !cleaned
            .chars()
            .all(|ch| ch.is_ascii_graphic() || ch == ' ' || ch == '\u{00B7}')
    {
        return false;
    }
    let lower = cleaned.to_ascii_lowercase();
    !cleaned.contains(['\\', '@'])
        && !cleaned.contains("..")
        && !cleaned.contains("://")
        && !cleaned.contains("ya29.")
        && !cleaned.contains("GOCSPX-")
        && !lower.contains("go-keyring-base64:")
        && !lower.starts_with("file:")
        && !lower.starts_with("unix:")
        && is_safe_provider_model_slash(cleaned)
}

pub(super) fn classify_model_name(raw: &str) -> ModelNameClass {
    if raw.trim().is_empty() {
        return ModelNameClass::Absent;
    }
    if raw.len() > MAX_MODEL_NAME_BYTES * 2 {
        return ModelNameClass::RejectedUntrusted;
    }
    let cleaned = terminal_text(raw);
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return ModelNameClass::Absent;
    }
    if !is_safe_model_name(&collapsed) {
        return ModelNameClass::RejectedUntrusted;
    }
    ModelNameClass::Valid(collapsed)
}

#[derive(Clone, Default)]
pub(super) struct StepRowMeta {
    pub(super) info: StepGenInfo,
    pub(super) turn_uuid: Option<String>,
    pub(super) request_id: Option<Vec<u8>>,
}

pub(super) fn decode_step_meta_fields(
    step_metadata: &[u8],
) -> (Option<i64>, Option<String>, Option<Vec<u8>>) {
    let mut secs = None;
    let mut turn_uuid = None;
    let mut request_id = None;
    let ok = visit_wire_fields(step_metadata, |num, val| match (num, val) {
        (1, WireValue::Bytes(inner)) => parse_timestamp_into(inner, &mut secs),
        (1, _) => Err(WireError),
        (12, WireValue::Bytes(raw)) => {
            if let Some(id) = parse_turn_uuid_bytes(raw) {
                turn_uuid = Some(id.to_string());
            }
            Ok(())
        }
        (35, WireValue::Bytes(raw)) => {
            if !raw.is_empty() && raw.len() <= 128 {
                request_id = Some(raw.to_vec());
            }
            Ok(())
        }
        _ => Ok(()),
    })
    .is_ok();
    if !ok {
        return (None, None, None);
    }
    let ts = secs.and_then(|s| i64::try_from(s).ok()).filter(|&s| s > 0);
    (ts, turn_uuid, request_id)
}

#[derive(Clone, Copy, Default)]
pub(super) struct StepGenInfo {
    pub(super) timestamp: Option<i64>,
    pub(super) status: Option<i64>,
}

pub(super) fn is_tps_eligible_status(status: StatsCallStatus) -> bool {
    matches!(status, StatsCallStatus::Ok | StatsCallStatus::Cleared)
}

pub(super) fn classify_step_status_from_flag(
    step_status: Option<i64>,
    has_error: bool,
) -> StatsCallStatus {
    if has_error {
        return StatsCallStatus::Error;
    }
    match step_status {
        Some(3) => StatsCallStatus::Ok,
        Some(5) => StatsCallStatus::Cleared,
        Some(4 | 7) => StatsCallStatus::Error,
        Some(6) => StatsCallStatus::Canceled,
        Some(12) => StatsCallStatus::Interrupted,
        Some(1 | 2 | 8 | 9 | 11) => StatsCallStatus::Running,
        _ => StatsCallStatus::Unknown,
    }
}

pub(super) fn decode_wrapped_timings(
    w: &ParsedWrapped<'_>,
    step_ok: bool,
) -> (Option<f64>, Option<f64>, Option<f64>) {
    if !w.present {
        return (None, None, None);
    }
    let ttft_seconds = w.ttft.as_positive_seconds();
    let streaming_seconds = w.streaming.as_positive_seconds();
    let duration_seconds = match (ttft_seconds, streaming_seconds) {
        (Some(t), Some(s)) if (t + s).is_finite() => Some(t + s),
        (Some(t), None) => Some(t),
        _ => None,
    };
    let output_tps = if step_ok && ttft_seconds.is_some() && matches!(w.retries, None | Some(0)) {
        match (w.has_usage && w.out_tok > 0, streaming_seconds) {
            (true, Some(ss)) if ss >= MIN_PERF_STREAMING_SECONDS => {
                let tps = w.out_tok as f64 / ss;
                (tps.is_finite() && tps > 0.0).then_some(tps)
            }
            _ => None,
        }
    } else {
        None
    };
    (ttft_seconds, duration_seconds, output_tps)
}

#[derive(Debug, Clone)]
pub(super) struct PerfSample {
    pub(super) model: String,
    pub(super) timestamp_seconds: i64,
    pub(super) ttft_seconds: f64,
    pub(super) output_tps: f64,
}

pub(super) struct PartialGenEvent {
    pub(super) model: String,
    pub(super) uncached_input_tokens: u64,
    pub(super) output_tokens: u64,
    pub(super) cached_tokens: u64,
    pub(super) total_tokens: u64,
    pub(super) embedded_ts: Option<i64>,
}

pub(super) fn build_partial_generation_event(w: &ParsedWrapped<'_>) -> Option<PartialGenEvent> {
    if !w.present || !w.has_usage {
        return None;
    }
    let model_id_cls = w
        .model_id
        .map(classify_model_name)
        .unwrap_or(ModelNameClass::Absent);
    let label_cls = w
        .label
        .map(classify_model_name)
        .unwrap_or(ModelNameClass::Absent);
    let uncached_input_tokens = w.sys_in.checked_add(w.raw_in)?;
    let generated = w.raw_in != 0 || w.out_tok != 0 || w.cached_tok != 0;
    let has_model = !matches!(model_id_cls, ModelNameClass::Absent)
        || !matches!(label_cls, ModelNameClass::Absent);
    if !generated && (!has_model || uncached_input_tokens == 0) {
        return None;
    }
    let embedded_ts = match w.embedded_ts {
        Some(raw) => {
            let s = i64::try_from(raw).ok()?;
            (s > 0).then_some(s)
        }
        None => None,
    };
    let total_tokens = uncached_input_tokens
        .checked_add(w.cached_tok)?
        .checked_add(w.out_tok)?;
    let model = match (label_cls, model_id_cls) {
        (ModelNameClass::Valid(lbl), _) => lbl,
        (_, ModelNameClass::Valid(mid)) => mid,
        _ => "Unknown".to_string(),
    };
    Some(PartialGenEvent {
        model,
        uncached_input_tokens,
        output_tokens: w.out_tok,
        cached_tokens: w.cached_tok,
        total_tokens,
        embedded_ts,
    })
}

pub(super) enum LiveTimingState {
    Parsed {
        has_error: bool,
        ttft_seconds: Option<f64>,
        duration_seconds: Option<f64>,
        eligible_tps: Option<f64>,
    },
    WireErr,
    NoBlob,
}

pub(super) struct ExtractedGenPayload {
    pub(super) turn_uuid: Option<String>,
    pub(super) request_id: Option<Vec<u8>>,
    pub(super) has_error: bool,
    pub(super) generated: bool,
    pub(super) archived_override: Option<GenerationEvent>,
    pub(super) partial_event: Option<PartialGenEvent>,
    pub(super) timing: LiveTimingState,
}

impl ExtractedGenPayload {
    pub(super) fn is_non_generated_error(&self) -> bool {
        self.has_error && !self.generated
    }

    pub(super) fn finalize(
        self,
        source_key: &str,
        generation_idx: i64,
        step_info: StepGenInfo,
    ) -> Option<InternalCallRecord> {
        let base_ev = match self.archived_override {
            Some(arch) => arch,
            None => {
                let partial = self.partial_event?;
                let timestamp_seconds = partial.embedded_ts.or(step_info.timestamp)?;
                GenerationEvent {
                    model: partial.model,
                    uncached_input_tokens: partial.uncached_input_tokens,
                    output_tokens: partial.output_tokens,
                    cached_tokens: partial.cached_tokens,
                    total_tokens: partial.total_tokens,
                    timestamp_seconds,
                }
            }
        };
        if jiff::Timestamp::from_second(base_ev.timestamp_seconds).is_err() {
            return None;
        }
        let (ttft_seconds, duration_seconds, output_tps, status) = match self.timing {
            LiveTimingState::Parsed {
                has_error,
                ttft_seconds,
                duration_seconds,
                eligible_tps,
            } => {
                let st = classify_step_status_from_flag(step_info.status, has_error);
                let tps = is_tps_eligible_status(st).then_some(eligible_tps).flatten();
                (ttft_seconds, duration_seconds, tps, st)
            }
            LiveTimingState::WireErr => (None, None, None, StatsCallStatus::Error),
            LiveTimingState::NoBlob => (None, None, None, StatsCallStatus::Archived),
        };
        Some(InternalCallRecord {
            source_key: source_key.to_string(),
            generation_idx,
            timestamp_seconds: base_ev.timestamp_seconds,
            model: base_ev.model,
            uncached_input_tokens: base_ev.uncached_input_tokens,
            cached_tokens: base_ev.cached_tokens,
            output_tokens: base_ev.output_tokens,
            total_tokens: base_ev.total_tokens,
            ttft_seconds,
            duration_seconds,
            output_tps,
            status,
        })
    }
}

pub(super) fn extract_gen_payload(
    blob: Option<&[u8]>,
    archived_override: Option<&GenerationEvent>,
) -> ExtractedGenPayload {
    match blob.map(parse_outer_blob) {
        Some(Ok(parsed)) => {
            let generated = parsed.wrapped_valid
                && parsed.wrapped.present
                && parsed.wrapped.has_usage
                && (parsed.wrapped.raw_in != 0
                    || parsed.wrapped.out_tok != 0
                    || parsed.wrapped.cached_tok != 0);
            let partial_event = if archived_override.is_none() && parsed.wrapped_valid {
                build_partial_generation_event(&parsed.wrapped)
            } else {
                None
            };
            let (ttft_seconds, duration_seconds, eligible_tps) = if parsed.wrapped_valid {
                decode_wrapped_timings(&parsed.wrapped, true)
            } else {
                (None, None, None)
            };
            ExtractedGenPayload {
                turn_uuid: parsed.turn_uuid.map(str::to_string),
                request_id: parsed
                    .wrapped_valid
                    .then_some(parsed.wrapped.request_id)
                    .flatten()
                    .map(<[u8]>::to_vec),
                has_error: parsed.has_error,
                generated,
                archived_override: archived_override.cloned(),
                partial_event,
                timing: LiveTimingState::Parsed {
                    has_error: parsed.has_error,
                    ttft_seconds,
                    duration_seconds,
                    eligible_tps,
                },
            }
        }
        Some(Err(_)) => ExtractedGenPayload {
            turn_uuid: None,
            request_id: None,
            has_error: true,
            generated: false,
            archived_override: archived_override.cloned(),
            partial_event: None,
            timing: LiveTimingState::WireErr,
        },
        None => ExtractedGenPayload {
            turn_uuid: None,
            request_id: None,
            has_error: false,
            generated: archived_override.is_some(),
            archived_override: archived_override.cloned(),
            partial_event: None,
            timing: LiveTimingState::NoBlob,
        },
    }
}

pub(super) fn quantile_sorted(sorted: &[f64], q: f64) -> f64 {
    debug_assert!(!sorted.is_empty());
    let n = sorted.len();
    if n == 1 {
        return sorted[0];
    }
    let pos = q * (n - 1) as f64;
    let lower = pos.floor() as usize;
    let upper = pos.ceil() as usize;
    if lower >= upper {
        sorted[lower]
    } else {
        let weight = pos - lower as f64;
        sorted[lower] + (sorted[upper] - sorted[lower]) * weight
    }
}

pub(super) fn compute_quantiles(sorted: &[f64]) -> StatsQuantilesDto {
    let p10 = quantile_sorted(sorted, 0.10);
    let p50 = quantile_sorted(sorted, 0.50).max(p10);
    let p90 = quantile_sorted(sorted, 0.90).max(p50);
    StatsQuantilesDto { p10, p50, p90 }
}

pub(super) fn build_performance_dto(
    mut ttft_samples: Vec<f64>,
    mut tps_samples: Vec<f64>,
    model_count: usize,
    source_count: usize,
) -> Option<StatsPerformanceDto> {
    if ttft_samples.is_empty() {
        return None;
    }
    ttft_samples.sort_by(f64::total_cmp);
    tps_samples.sort_by(f64::total_cmp);
    Some(StatsPerformanceDto {
        sample_count: ttft_samples.len() as u64,
        model_count: model_count as u64,
        source_count: source_count as u64,
        ttft_seconds: compute_quantiles(&ttft_samples),
        output_tps: compute_quantiles(&tps_samples),
    })
}
