use rquickjs::{Ctx, Exception, Object, Result as QjsResult, Value};

/// Evaluates a classic script in sloppy mode, like a browser worker script. rquickjs defaults to strict.
pub(crate) fn eval_sloppy(ctx: &Ctx<'_>, source: Vec<u8>) -> QjsResult<()> {
    let mut options = rquickjs::context::EvalOptions::default();
    options.strict = false;
    ctx.eval_with_options::<(), _>(source, options)
}

pub(crate) fn format_error(ctx: &Ctx<'_>, err: rquickjs::Error) -> String {
    if matches!(err, rquickjs::Error::Exception) {
        let exc = ctx.catch();
        if let Some(obj) = exc.as_object() {
            let msg = obj
                .get::<_, String>("message")
                .ok()
                .unwrap_or_else(|| format!("{exc:?}"));
            let name = obj
                .get::<_, String>("name")
                .ok()
                .unwrap_or_else(|| "Error".to_string());
            let stack = obj.get::<_, String>("stack").ok().unwrap_or_default();
            if stack.is_empty() {
                return format!("{name}: {msg}");
            }
            return format!("{name}: {msg}\n{stack}");
        }
        if let Some(s) = val_to_str(&exc) {
            return s;
        }
        return format!("{exc:?}");
    }
    format!("{err}")
}

pub(crate) fn throw_err(ctx: &Ctx<'_>, msg: impl AsRef<str>) -> rquickjs::Error {
    Exception::throw_message(ctx, msg.as_ref())
}

pub(crate) fn throw_type(ctx: &Ctx<'_>, msg: impl AsRef<str>) -> rquickjs::Error {
    Exception::throw_type(ctx, msg.as_ref())
}

pub(crate) fn throw_range(ctx: &Ctx<'_>, msg: impl AsRef<str>) -> rquickjs::Error {
    Exception::throw_range(ctx, msg.as_ref())
}

pub(crate) fn val_to_str(v: &Value<'_>) -> Option<String> {
    v.as_string().and_then(|s| s.to_string().ok())
}

pub(crate) fn val_to_f64(v: &Value<'_>) -> Option<f64> {
    v.as_number().or_else(|| v.as_int().map(f64::from))
}

pub(crate) fn val_to_bool(v: &Value<'_>) -> bool {
    if let Some(b) = v.as_bool() {
        return b;
    }
    if let Some(n) = val_to_f64(v) {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(s) = val_to_str(v) {
        return !s.is_empty();
    }
    v.is_object() || v.is_function()
}

pub(crate) fn get_str<'js>(obj: &Object<'js>, key: &str) -> Option<String> {
    let v: Value<'js> = obj.get(key).ok()?;
    val_to_str(&v)
}

pub(crate) fn get_num<'js>(obj: &Object<'js>, key: &str) -> Option<f64> {
    let v: Value<'js> = obj.get(key).ok()?;
    val_to_f64(&v)
}

pub(crate) fn get_bool<'js>(obj: &Object<'js>, key: &str) -> Option<bool> {
    let v: Value<'js> = obj.get(key).ok()?;
    v.as_bool()
}

pub(crate) fn arr_len(obj: &Object<'_>) -> usize {
    get_num(obj, "length").unwrap_or(0.0).max(0.0) as usize
}

pub(crate) fn arr_get<'js>(obj: &Object<'js>, idx: usize) -> QjsResult<Value<'js>> {
    obj.get(idx as u32)
}

pub(crate) fn run_jobs(ctx: &Ctx<'_>) {
    let watch = crate::limits::of(ctx);
    unsafe {
        let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
        let mut pctx = std::ptr::null_mut();
        while !watch.as_ref().is_some_and(|watch| watch.stopped())
            && rquickjs::qjs::JS_ExecutePendingJob(rt, &mut pctx) > 0
        {}
    }
}

pub(crate) fn compile_script_bytecode(
    ctx: &Ctx<'_>,
    script: &str,
    filename: &str,
) -> Result<(rquickjs::qjs::JSValue, Vec<u8>), String> {
    use rquickjs::qjs;
    let c_code = std::ffi::CString::new(script)
        .map_err(|_| "JS source contains interior NUL byte".to_string())?;
    let c_file = std::ffi::CString::new(filename).unwrap_or_else(|_| {
        std::ffi::CString::new("app.js").expect("static filename")
    });
    let ctx_ptr = ctx.as_raw().as_ptr();
    let val = unsafe {
        qjs::JS_Eval(
            ctx_ptr,
            c_code.as_ptr(),
            script.len() as _,
            c_file.as_ptr(),
            (qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY) as i32,
        )
    };
    if unsafe { qjs::JS_IsException(val) } {
        unsafe { qjs::JS_FreeValue(ctx_ptr, val) };
        let exc = ctx.catch();
        return Err(format!("JS compile error: {}", exc_to_string(ctx, &exc)));
    }
    let mut len = 0;
    let ptr = unsafe {
        qjs::JS_WriteObject(
            ctx_ptr,
            &mut len,
            val,
            qjs::JS_WRITE_OBJ_BYTECODE as i32,
        )
    };
    if ptr.is_null() {
        unsafe { qjs::JS_FreeValue(ctx_ptr, val) };
        let exc = ctx.catch();
        return Err(format!("JS bytecode serialize error: {}", exc_to_string(ctx, &exc)));
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec();
    unsafe { qjs::js_free(ctx_ptr, ptr as *mut core::ffi::c_void) };
    Ok((val, bytes))
}

pub(crate) fn eval_compiled_jsval(
    ctx: &Ctx<'_>,
    val: rquickjs::qjs::JSValue,
) -> Result<(), String> {
    use rquickjs::qjs;
    let ctx_ptr = ctx.as_raw().as_ptr();
    let res = unsafe { qjs::JS_EvalFunction(ctx_ptr, val) };
    if unsafe { qjs::JS_IsException(res) } {
        unsafe { qjs::JS_FreeValue(ctx_ptr, res) };
        let exc = ctx.catch();
        return Err(format!("JS eval error: {}", exc_to_string(ctx, &exc)));
    }
    unsafe { qjs::JS_FreeValue(ctx_ptr, res) };
    Ok(())
}

pub(crate) fn eval_script_bytecode(ctx: &Ctx<'_>, bytecode: &[u8]) -> Result<(), String> {
    use rquickjs::qjs;
    let ctx_ptr = ctx.as_raw().as_ptr();
    let obj = unsafe {
        qjs::JS_ReadObject(
            ctx_ptr,
            bytecode.as_ptr(),
            bytecode.len() as _,
            qjs::JS_READ_OBJ_BYTECODE as i32,
        )
    };
    if unsafe { qjs::JS_IsException(obj) } {
        unsafe { qjs::JS_FreeValue(ctx_ptr, obj) };
        let exc = ctx.catch();
        return Err(format!("JS bytecode read error: {}", exc_to_string(ctx, &exc)));
    }
    eval_compiled_jsval(ctx, obj)
}

fn exc_to_string<'js>(ctx: &Ctx<'js>, exc: &Value<'js>) -> String {
    if let Some(obj) = exc.as_object() {
        let msg = obj.get::<_, String>("message").ok();
        let stk = obj.get::<_, String>("stack").ok();
        match (msg, stk) {
            (Some(m), Some(s)) if !s.is_empty() => format!("{m}\n{s}"),
            (Some(m), _) => m,
            _ => val_to_str(exc).unwrap_or_else(|| format!("{exc:?}")),
        }
    } else {
        let _ = ctx;
        val_to_str(exc).unwrap_or_else(|| format!("{exc:?}"))
    }
}
