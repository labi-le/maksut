//! Proc-macro crate providing the `#[retryable]` attribute.
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        clippy::wildcard_enum_match_arm,
        reason = "test scaffolding is not product code"
    )
)]

use proc_macro2::{Ident, Span, TokenStream, TokenTree};
use quote::{format_ident, quote};
use syn::{Attribute, FnArg, ItemFn, Pat, PatType, Type};

/// The closed set of plans; the attribute name maps to exactly one variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Category {
    AtLeastOnce,
    AtMostOnce,
}

/// Parsed `#[retryable(plan = ..., ...)]` arguments.
#[derive(Debug)]
pub(crate) struct Args {
    pub(crate) plan: Ident,
    pub(crate) category: Category,
}

/// Parses the attribute arguments: comma-separated items, each either
/// `plan = <Variant>` or a bare `at_least_once` / `at_most_once` flag.
pub(crate) fn parse_args(input: TokenStream) -> syn::Result<Args> {
    let tokens: Vec<TokenTree> = input.into_iter().collect();
    let mut plan: Option<Ident> = None;
    let mut category: Option<Category> = None;
    let mut i = 0;
    while i < tokens.len() {
        let key = match tokens.get(i) {
            Some(TokenTree::Ident(id)) => id.clone(),
            Some(other) => {
                return Err(syn::Error::new(
                    other.span(),
                    "expected `plan = ...` or a category flag",
                ));
            }
            None => break,
        };
        let key_str = key.to_string();
        match key_str.as_str() {
            "plan" => {
                i += 1;
                match tokens.get(i) {
                    Some(TokenTree::Punct(p)) if p.as_char() == '=' => {}
                    Some(other) => {
                        return Err(syn::Error::new(other.span(), "expected `=` after `plan`"));
                    }
                    None => {
                        return Err(syn::Error::new(key.span(), "expected `=` after `plan`"));
                    }
                }
                i += 1;
                let ident = match tokens.get(i) {
                    Some(TokenTree::Ident(id)) => id.clone(),
                    Some(TokenTree::Literal(lit)) => {
                        return Err(syn::Error::new(
                            lit.span(),
                            "plan must be a variant name, e.g. `plan = Llm`, not a string literal",
                        ));
                    }
                    Some(other) => {
                        return Err(syn::Error::new(
                            other.span(),
                            "expected a variant name after `plan = `",
                        ));
                    }
                    None => {
                        return Err(syn::Error::new(
                            key.span(),
                            "expected a variant name after `plan = `",
                        ));
                    }
                };
                if plan.is_some() {
                    return Err(syn::Error::new(ident.span(), "duplicate `plan` argument"));
                }
                plan = Some(ident);
                i += 1;
            }
            "at_least_once" => {
                if category.is_some() {
                    return Err(syn::Error::new(
                        key.span(),
                        "both `at_least_once` and another category flag were given",
                    ));
                }
                category = Some(Category::AtLeastOnce);
                i += 1;
            }
            "at_most_once" => {
                if category.is_some() {
                    return Err(syn::Error::new(
                        key.span(),
                        "both `at_most_once` and another category flag were given",
                    ));
                }
                category = Some(Category::AtMostOnce);
                i += 1;
            }
            _ => {
                return Err(syn::Error::new(
                    key.span(),
                    "unknown key; expected `plan`, `at_least_once` or `at_most_once`",
                ));
            }
        }
        // skip optional comma
        if let Some(TokenTree::Punct(p)) = tokens.get(i)
            && p.as_char() == ','
        {
            i += 1;
            continue;
        }
        if i >= tokens.len() {
            break;
        }
        if let Some(other) = tokens.get(i) {
            return Err(syn::Error::new(
                other.span(),
                "expected `,` between arguments",
            ));
        }
        break;
    }
    let resolved_plan =
        plan.ok_or_else(|| syn::Error::new(Span::call_site(), "missing `plan` argument"))?;
    let resolved_category = category.ok_or_else(|| {
        syn::Error::new(
            Span::call_site(),
            "missing category flag: `at_least_once` or `at_most_once`",
        )
    })?;
    Ok(Args {
        plan: resolved_plan,
        category: resolved_category,
    })
}

/// Validates the annotated function's signature. Returns `Err(syn::Error)` with a
/// human-readable message when the shape is wrong.
pub(crate) fn validate_signature(item: &ItemFn) -> syn::Result<()> {
    if item.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            &item.sig,
            "`#[retryable]` requires an `async fn`",
        ));
    }
    if item.sig.unsafety.is_some() {
        return Err(syn::Error::new_spanned(
            &item.sig,
            "`#[retryable]` does not support `unsafe fn`",
        ));
    }
    if item.sig.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &item.sig.generics.where_clause,
            "`#[retryable]` does not support `where` clauses",
        ));
    }
    if !item.sig.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.sig.generics,
            "`#[retryable]` does not support generic parameters",
        ));
    }
    let inputs: Vec<&FnArg> = item.sig.inputs.iter().collect();
    let (ctx_arg, deadline_arg) = match (inputs.first(), inputs.get(1)) {
        (Some(ctx), Some(deadline)) => (*ctx, *deadline),
        _ => {
            return Err(syn::Error::new_spanned(
                &item.sig.inputs,
                "`#[retryable]` requires `ctx: AttemptCtx` and `deadline: time::Instant` as the first two parameters",
            ));
        }
    };
    let ctx_pat = typed_pat(ctx_arg)?;
    if !is_attempt_ctx_type(&ctx_pat.ty) {
        return Err(syn::Error::new_spanned(
            &ctx_pat.ty,
            "first parameter must be `ctx: AttemptCtx`",
        ));
    }
    let deadline_pat = typed_pat(deadline_arg)?;
    if !is_instant_type(&deadline_pat.ty) {
        return Err(syn::Error::new_spanned(
            &deadline_pat.ty,
            "second parameter must be `deadline: time::Instant`",
        ));
    }
    for arg in &inputs {
        let typed = typed_pat(arg)?;
        match &*typed.pat {
            Pat::Ident(pi) => {
                if pi.ident == "self" {
                    return Err(syn::Error::new_spanned(
                        &typed.pat,
                        "`#[retryable]` does not support methods with `self`",
                    ));
                }
            }
            Pat::Const(_)
            | Pat::Lit(_)
            | Pat::Macro(_)
            | Pat::Or(_)
            | Pat::Paren(_)
            | Pat::Path(_)
            | Pat::Range(_)
            | Pat::Reference(_)
            | Pat::Rest(_)
            | Pat::Slice(_)
            | Pat::Struct(_)
            | Pat::Tuple(_)
            | Pat::TupleStruct(_)
            | Pat::Type(_)
            | Pat::Verbatim(_)
            | Pat::Wild(_) => {
                return Err(syn::Error::new_spanned(
                    &typed.pat,
                    "parameters must be simple identifiers",
                ));
            }
            &_ => {
                return Err(syn::Error::new_spanned(
                    &typed.pat,
                    "parameters must be simple identifiers",
                ));
            }
        }
    }
    Ok(())
}

fn typed_pat(arg: &FnArg) -> syn::Result<&PatType> {
    match arg {
        FnArg::Typed(pat) => Ok(pat),
        FnArg::Receiver(_) => Err(syn::Error::new_spanned(
            arg,
            "parameters must be typed bindings, not `self`",
        )),
    }
}

fn is_attempt_ctx_type(ty: &Type) -> bool {
    match ty {
        Type::Path(tp) => {
            let segments: Vec<String> = tp
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            segments.last().map(|s| s.as_str()) == Some("AttemptCtx")
        }
        Type::Array(_)
        | Type::BareFn(_)
        | Type::Group(_)
        | Type::ImplTrait(_)
        | Type::Infer(_)
        | Type::Macro(_)
        | Type::Never(_)
        | Type::Paren(_)
        | Type::Ptr(_)
        | Type::Reference(_)
        | Type::Slice(_)
        | Type::TraitObject(_)
        | Type::Tuple(_)
        | Type::Verbatim(_)
        | &_ => false,
    }
}

fn is_instant_type(ty: &Type) -> bool {
    match ty {
        Type::Path(tp) => {
            let segments: Vec<String> = tp
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            let joined = segments.join("::");
            match joined.as_str() {
                "time::Instant" | "Instant" => true,
                _ => {
                    segments.last().map(|s| s.as_str()) == Some("Instant")
                        && segments.len() == 2
                        && segments.first().map(|s| s.as_str()) == Some("time")
                }
            }
        }
        Type::Array(_)
        | Type::BareFn(_)
        | Type::Group(_)
        | Type::ImplTrait(_)
        | Type::Infer(_)
        | Type::Macro(_)
        | Type::Never(_)
        | Type::Paren(_)
        | Type::Ptr(_)
        | Type::Reference(_)
        | Type::Slice(_)
        | Type::TraitObject(_)
        | Type::Tuple(_)
        | Type::Verbatim(_)
        | &_ => false,
    }
}

/// Builds the expanded token stream for `#[retryable]`.
fn expand(item: &ItemFn, args: &Args) -> syn::Result<TokenStream> {
    let fn_name = &item.sig.ident;
    let body_fn = format_ident!("__maksut_retry_body_{}", fn_name);
    let attrs: Vec<&Attribute> = item.attrs.iter().collect();

    let inputs: Vec<&FnArg> = item.sig.inputs.iter().collect();

    let mut body_params_full = Vec::new();
    let mut wrapper_params = Vec::new();
    let mut wrapper_call_args = Vec::new();
    let mut copy_asserts = Vec::new();
    for (i, arg) in inputs.iter().enumerate() {
        let typed = match arg {
            FnArg::Typed(pat) => pat,
            FnArg::Receiver(_) => {
                return Err(syn::Error::new_spanned(
                    arg,
                    "parameters must be typed bindings, not `self`",
                ));
            }
        };
        let ident = match &*typed.pat {
            Pat::Ident(pi) => pi.ident.clone(),
            Pat::Const(_)
            | Pat::Lit(_)
            | Pat::Macro(_)
            | Pat::Or(_)
            | Pat::Paren(_)
            | Pat::Path(_)
            | Pat::Range(_)
            | Pat::Reference(_)
            | Pat::Rest(_)
            | Pat::Slice(_)
            | Pat::Struct(_)
            | Pat::Tuple(_)
            | Pat::TupleStruct(_)
            | Pat::Type(_)
            | Pat::Verbatim(_)
            | Pat::Wild(_)
            | &_ => {
                return Err(syn::Error::new_spanned(
                    &typed.pat,
                    "parameters must be simple identifiers",
                ));
            }
        };
        let ty = &typed.ty;
        body_params_full.push(quote! { #ident: #ty });
        if i == 0 {
            // ctx is dropped from the public wrapper.
            continue;
        }
        wrapper_params.push(quote! { #ident: #ty });
        if i > 1 {
            wrapper_call_args.push(quote! { #ident });
            copy_asserts.push(quote! { __maksut_assert_copy(&#ident); });
        }
    }

    let ctx_ident = match inputs.first() {
        Some(FnArg::Typed(pat)) => match &*pat.pat {
            Pat::Ident(pi) => pi.ident.clone(),
            Pat::Const(_)
            | Pat::Lit(_)
            | Pat::Macro(_)
            | Pat::Or(_)
            | Pat::Paren(_)
            | Pat::Path(_)
            | Pat::Range(_)
            | Pat::Reference(_)
            | Pat::Rest(_)
            | Pat::Slice(_)
            | Pat::Struct(_)
            | Pat::Tuple(_)
            | Pat::TupleStruct(_)
            | Pat::Type(_)
            | Pat::Verbatim(_)
            | Pat::Wild(_)
            | &_ => {
                return Err(syn::Error::new_spanned(
                    &pat.pat,
                    "parameters must be simple identifiers",
                ));
            }
        },
        Some(_) => {
            return Err(syn::Error::new_spanned(
                &item.sig.inputs,
                "first parameter must be a typed binding",
            ));
        }
        None => {
            return Err(syn::Error::new_spanned(
                &item.sig.inputs,
                "first parameter must be a typed binding",
            ));
        }
    };
    let deadline_ident = match inputs.get(1) {
        Some(FnArg::Typed(pat)) => match &*pat.pat {
            Pat::Ident(pi) => pi.ident.clone(),
            Pat::Const(_)
            | Pat::Lit(_)
            | Pat::Macro(_)
            | Pat::Or(_)
            | Pat::Paren(_)
            | Pat::Path(_)
            | Pat::Range(_)
            | Pat::Reference(_)
            | Pat::Rest(_)
            | Pat::Slice(_)
            | Pat::Struct(_)
            | Pat::Tuple(_)
            | Pat::TupleStruct(_)
            | Pat::Type(_)
            | Pat::Verbatim(_)
            | Pat::Wild(_)
            | &_ => {
                return Err(syn::Error::new_spanned(
                    &pat.pat,
                    "parameters must be simple identifiers",
                ));
            }
        },
        Some(_) => {
            return Err(syn::Error::new_spanned(
                &item.sig.inputs,
                "second parameter must be a typed binding",
            ));
        }
        None => {
            return Err(syn::Error::new_spanned(
                &item.sig.inputs,
                "second parameter must be a typed binding",
            ));
        }
    };

    let return_ty = &item.sig.output;
    let body = &item.block;
    let plan_variant = &args.plan;
    let category = match args.category {
        Category::AtLeastOnce => quote! { Category::AtLeastOnce },
        Category::AtMostOnce => quote! { Category::AtMostOnce },
    };

    let vis = &item.vis;
    let expansion = quote! {
        async fn #body_fn(#(#body_params_full),*) #return_ty {
            #body
        }

        #(#attrs)*
        #vis async fn #fn_name(#(#wrapper_params),*) #return_ty {
            fn __maksut_assert_copy<T: Copy>(_: &T) {}
            #(#copy_asserts)*
            crate::retry::run(
                crate::retry::Plan::#plan_variant.settings(&crate::config::config().retry),
                #category,
                #deadline_ident,
                |#ctx_ident| #body_fn(#ctx_ident, #deadline_ident #(, #wrapper_call_args)*),
            ).await
        }
    };

    Ok(expansion)
}

/// The proc-macro attribute entry point.
#[proc_macro_attribute]
pub fn retryable(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    let result = (|| -> syn::Result<TokenStream> {
        let args = parse_args(attr.into())?;
        let function: ItemFn = syn::parse2(item.into())?;
        validate_signature(&function)?;
        expand(&function, &args)
    })();

    match result {
        Ok(ts) => ts.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

#[cfg(test)]
mod expand_test;
#[cfg(test)]
mod parse_test;
