//! Tests for `validate_signature`.

use super::*;
use syn::{ItemFn, parse_str};

fn fn_of(source: &str) -> ItemFn {
    parse_str::<ItemFn>(source).unwrap()
}

#[test]
fn accepts_a_well_formed_async_fn() {
    let item = fn_of(
        "async fn download(ctx: AttemptCtx, deadline: time::Instant, url: &Url) -> Result<u32, E> { todo!() }",
    );
    assert!(validate_signature(&item).is_ok());
}

#[test]
fn rejects_sync_fn() {
    let item = fn_of("fn f(ctx: AttemptCtx, deadline: time::Instant) -> u32 { 0 }");
    let err = validate_signature(&item).unwrap_err();
    assert!(err.to_string().contains("async"), "{err}");
}

#[test]
fn rejects_missing_ctx() {
    let item = fn_of("async fn f(deadline: time::Instant) -> u32 { 0 }");
    let err = validate_signature(&item).unwrap_err();
    assert!(err.to_string().contains("ctx"), "{err}");
}

#[test]
fn rejects_missing_deadline() {
    let item = fn_of("async fn f(ctx: AttemptCtx) -> u32 { 0 }");
    let err = validate_signature(&item).unwrap_err();
    assert!(
        err.to_string().contains("deadline") || err.to_string().contains("first two parameters"),
        "{err}"
    );
}

#[test]
fn rejects_self() {
    let item = fn_of("async fn f(&self, ctx: AttemptCtx, deadline: time::Instant) -> u32 { 0 }");
    let err = validate_signature(&item).unwrap_err();
    assert!(
        err.to_string().contains("self") || err.to_string().contains("typed binding"),
        "{err}"
    );
}

#[test]
fn rejects_unsafe_fn() {
    let item = fn_of("async unsafe fn f(ctx: AttemptCtx, deadline: time::Instant) -> u32 { 0 }");
    let err = validate_signature(&item).unwrap_err();
    assert!(err.to_string().contains("unsafe"), "{err}");
}

#[test]
fn rejects_where_clause() {
    let item =
        fn_of("async fn f(ctx: AttemptCtx, deadline: time::Instant) -> u32 where u32: Copy { 0 }");
    let err = validate_signature(&item).unwrap_err();
    assert!(err.to_string().contains("where"), "{err}");
}

#[test]
fn rejects_generic_parameters() {
    let item = fn_of("async fn f<T>(ctx: AttemptCtx, deadline: time::Instant, x: T) -> u32 { 0 }");
    let err = validate_signature(&item).unwrap_err();
    assert!(err.to_string().contains("generic"), "{err}");
}

#[test]
fn rejects_wrong_first_param_type() {
    let item = fn_of("async fn f(ctx: u32, deadline: time::Instant) -> u32 { 0 }");
    let err = validate_signature(&item).unwrap_err();
    assert!(err.to_string().contains("AttemptCtx"), "{err}");
}

#[test]
fn rejects_wrong_second_param_type() {
    let item = fn_of("async fn f(ctx: AttemptCtx, deadline: u32) -> u32 { 0 }");
    let err = validate_signature(&item).unwrap_err();
    assert!(err.to_string().contains("Instant"), "{err}");
}
