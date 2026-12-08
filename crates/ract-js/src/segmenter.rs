//! `Intl.Segmenter` backed by UAX #29 (`unicode-segmentation`).
//!
//! The native `__ract_segment(text, granularity)` returns a flat array of
//! `[utf16Index, segment, isWordLike]` triples; `SEGMENTER_JS` builds the
//! public `Segmenter` / `Segments` API on top of it.
//! shortcut: word and sentence breaks use UAX #29 default rules only (no Thai/Lao/Khmer dictionary, no CJK word splitting, locale ignored), upgrade to ICU4X's segmenter when locale-specific dictionary breaking is needed.

use rquickjs::{Array, Ctx, Function, Result as QjsResult};
use unicode_segmentation::UnicodeSegmentation;

use crate::qjs::{format_error, throw_range};

fn native_segment<'js>(ctx: Ctx<'js>, text: String, granularity: String) -> QjsResult<Array<'js>> {
    let pieces: Vec<(usize, &str)> = match granularity.as_str() {
        "grapheme" => text.grapheme_indices(true).collect(),
        "word" => text.split_word_bound_indices().collect(),
        "sentence" => text.split_sentence_bound_indices().collect(),
        _ => return Err(throw_range(&ctx, "Invalid Intl.Segmenter granularity")),
    };
    let array = Array::new(ctx.clone())?;
    // Segments are contiguous and ascending, so counting only the bytes between
    // consecutive boundaries keeps the UTF-16 conversion linear.
    let mut last_byte = 0usize;
    let mut utf16 = 0usize;
    for (slot, (byte, piece)) in pieces.into_iter().enumerate() {
        utf16 += text[last_byte..byte].encode_utf16().count();
        last_byte = byte;
        let word_like = granularity == "word" && piece.chars().any(char::is_alphanumeric);
        array.set(slot * 3, utf16 as f64)?;
        array.set(slot * 3 + 1, rquickjs::String::from_str(ctx.clone(), piece)?)?;
        array.set(slot * 3 + 2, word_like)?;
    }
    Ok(array)
}

pub fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let func = Function::new(ctx.clone(), native_segment).map_err(|e| format_error(ctx, e))?;
    ctx.globals().set("__ract_segment", func).map_err(|e| format_error(ctx, e))?;
    ctx.eval::<(), _>(SEGMENTER_JS)
        .map_err(|e| format!("Failed to load Intl.Segmenter: {}", format_error(ctx, e)))
}

const SEGMENTER_JS: &str = r##"
(function (global) {
  global.Intl = global.Intl || {};
  const Intl = global.Intl;
  if (typeof Intl.Segmenter === "function") return;

  const GRANULARITIES = ["grapheme", "word", "sentence"];
  const LOCALE_MATCHERS = ["lookup", "best fit"];
  const WELL_FORMED = /^[A-Za-z]{2,8}(-[A-Za-z0-9]{1,8})*$/;
  const isLocale = (l) => typeof l === "string" && WELL_FORMED.test(l);
  // shortcut: unpaired surrogates become U+FFFD before segmenting (Rust strings cannot hold them; the code-unit length is kept), upgrade to byte-exact UTF-16 segmentation if a segment must echo a lone surrogate.
  const LONE_SURROGATE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;

  function localeOf(locales) {
    const first = Array.isArray(locales) ? locales[0] : locales;
    if (isLocale(first)) return first;
    const fallback = typeof Intl.DateTimeFormat === "function"
      ? new Intl.DateTimeFormat().resolvedOptions().locale
      : undefined;
    return isLocale(fallback) ? fallback : "en-US";
  }

  class Segments {
    #granularity;
    #input;
    #list = null;

    constructor(granularity, input) {
      this.#granularity = granularity;
      this.#input = input;
    }

    #data(s) {
      const data = { segment: s.segment, index: s.index, input: this.#input };
      if (this.#granularity === "word") data.isWordLike = s.isWordLike;
      return data;
    }

    #segments() {
      if (this.#list === null) {
        const flat = __ract_segment(this.#input.replace(LONE_SURROGATE, "�"), this.#granularity);
        const list = [];
        for (let i = 0; i < flat.length; i += 3) {
          list.push({ index: flat[i], segment: flat[i + 1], isWordLike: flat[i + 2] });
        }
        this.#list = list;
      }
      return this.#list;
    }

    *[Symbol.iterator]() {
      for (const s of this.#segments()) yield this.#data(s);
    }

    containing(index) {
      const n = index === undefined ? 0 : Math.trunc(Number(index)) || 0;
      if (n < 0 || n >= this.#input.length) return undefined;
      const list = this.#segments();
      let lo = 0;
      let hi = list.length - 1;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        const s = list[mid];
        if (n < s.index) hi = mid - 1;
        else if (n >= s.index + s.segment.length) lo = mid + 1;
        else return this.#data(s);
      }
      return undefined;
    }
  }

  class Segmenter {
    #locale;
    #granularity;

    constructor(locales, options) {
      const opts = options === undefined ? {} : Object(options);
      const granularity = opts.granularity === undefined ? "grapheme" : String(opts.granularity);
      if (!GRANULARITIES.includes(granularity)) {
        throw new RangeError(`Value ${granularity} out of range for Intl.Segmenter options property granularity`);
      }
      if (opts.localeMatcher !== undefined && !LOCALE_MATCHERS.includes(String(opts.localeMatcher))) {
        throw new RangeError(`Value ${opts.localeMatcher} out of range for Intl.Segmenter options property localeMatcher`);
      }
      this.#locale = localeOf(locales);
      this.#granularity = granularity;
    }

    static supportedLocalesOf(locales) {
      if (locales === undefined) return [];
      const list = typeof locales === "string" ? [locales] : Array.from(locales);
      for (const l of list) {
        if (!isLocale(l)) throw new RangeError(`Incorrect locale information provided: ${l}`);
      }
      return list.slice();
    }

    resolvedOptions() {
      return { locale: this.#locale, granularity: this.#granularity };
    }

    segment(input) {
      return new Segments(this.#granularity, String(input));
    }

    get [Symbol.toStringTag]() {
      return "Intl.Segmenter";
    }
  }

  Object.defineProperty(Intl, "Segmenter", { value: Segmenter, writable: true, configurable: true });
})(globalThis);
"##;
