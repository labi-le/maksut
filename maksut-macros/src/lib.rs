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

/// Retry budget category the annotated item runs under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Category {
    /// The operation is idempotent and may be replayed.
    AtLeastOnce,
    /// The operation must not replay a possibly-delivered request.
    AtMostOnce,
}

/// Parsed `#[retryable(...)]` arguments.
#[derive(Debug)]
pub(crate) struct Args {
    /// Plan variant named by `plan = ...`.
    plan: Ident,
    /// Category flag: `at_least_once` or `at_most_once`.
    category: Category,
}

/// Advances a token index without wrapping, one past the current position.
const fn next_index(index: usize) -> usize {
    index.saturating_add(1)
}

/// Parses the value of a `plan = <Variant>` argument.
///
/// Returns the variant identifier and the index following it.
///
/// # Errors
///
/// Returns an error when `=`, the value, or a bare variant name is missing.
fn parse_plan_value(
    tokens: &[TokenTree],
    index: usize,
    key: &Ident,
) -> syn::Result<(Ident, usize)> {
    match tokens.get(index) {
        Some(TokenTree::Punct(punct)) if punct.as_char() == '=' => {}
        Some(other) => {
            return Err(syn::Error::new(other.span(), "expected `=` after `plan`"));
        }
        None => {
            return Err(syn::Error::new(key.span(), "expected `=` after `plan`"));
        }
    }
    let value_index = next_index(index);
    let ident = match tokens.get(value_index) {
        Some(TokenTree::Ident(ident)) => ident.clone(),
        Some(TokenTree::Literal(literal)) => {
            return Err(syn::Error::new(
                literal.span(),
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
    Ok((ident, next_index(value_index)))
}

/// Records a category flag, rejecting a second one.
///
/// # Errors
///
/// Returns an error when a category flag was already recorded.
fn set_category(category: &mut Option<Category>, value: Category, key: &Ident) -> syn::Result<()> {
    if category.is_some() {
        return Err(syn::Error::new(
            key.span(),
            "both `at_least_once` and another category flag were given",
        ));
    }
    *category = Some(value);
    Ok(())
}

/// Combines the parsed plan and category, rejecting missing pieces.
///
/// # Errors
///
/// Returns an error when `plan` or a category flag is missing.
fn resolve_args(plan: Option<Ident>, category: Option<Category>) -> syn::Result<Args> {
    let plan_ident =
        plan.ok_or_else(|| syn::Error::new(Span::call_site(), "missing `plan` argument"))?;
    let category_flag = category.ok_or_else(|| {
        syn::Error::new(
            Span::call_site(),
            "missing category flag: `at_least_once` or `at_most_once`",
        )
    })?;
    Ok(Args {
        plan: plan_ident,
        category: category_flag,
    })
}

/// Parses the attribute arguments: comma-separated items, each either
/// `plan = <Variant>` or a bare `at_least_once` / `at_most_once` flag.
///
/// # Errors
///
/// Returns an error for an unknown key, a malformed `plan` argument, a missing
/// plan or category, or a repeated argument.
pub(crate) fn parse_args(input: TokenStream) -> syn::Result<Args> {
    let tokens: Vec<TokenTree> = input.into_iter().collect();
    let mut plan: Option<Ident> = None;
    let mut category: Option<Category> = None;
    let mut index = 0;
    while index < tokens.len() {
        let key = match tokens.get(index) {
            Some(TokenTree::Ident(ident)) => ident.clone(),
            Some(other) => {
                return Err(syn::Error::new(
                    other.span(),
                    "expected `plan = ...` or a category flag",
                ));
            }
            None => break,
        };
        match key.to_string().as_str() {
            "plan" => {
                let (ident, next) = parse_plan_value(&tokens, next_index(index), &key)?;
                if plan.is_some() {
                    return Err(syn::Error::new(ident.span(), "duplicate `plan` argument"));
                }
                plan = Some(ident);
                index = next;
            }
            "at_least_once" => {
                set_category(&mut category, Category::AtLeastOnce, &key)?;
                index = next_index(index);
            }
            "at_most_once" => {
                set_category(&mut category, Category::AtMostOnce, &key)?;
                index = next_index(index);
            }
            _ => {
                return Err(syn::Error::new(
                    key.span(),
                    "unknown key; expected `plan`, `at_least_once` or `at_most_once`",
                ));
            }
        }
        if let Some(TokenTree::Punct(punct)) = tokens.get(index)
            && punct.as_char() == ','
        {
            index = next_index(index);
            continue;
        }
        if index >= tokens.len() {
            break;
        }
        if let Some(other) = tokens.get(index) {
            return Err(syn::Error::new(
                other.span(),
                "expected `,` between arguments",
            ));
        }
        break;
    }
    resolve_args(plan, category)
}

/// Validates the annotated function's signature.
///
/// # Errors
///
/// Returns an error describing the first unsupported part of the signature: a
/// non-`async` or `unsafe` function, generics or a `where` clause, missing
/// `ctx`/`deadline` parameters, or a parameter that is not a simple identifier.
pub(crate) fn validate_signature(item: &ItemFn) -> syn::Result<()> {
    if item.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            &item.sig,
            "`#[retryable]` requires an `async fn`",
        ));
    }
    if matches!(item.sig.safety, syn::Safety::Unsafe(_)) {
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
            Pat::Ident(pat_ident) => {
                if pat_ident.ident == "self" {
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
            | Pat::Wild(_)
            | _ => {
                return Err(syn::Error::new_spanned(
                    &typed.pat,
                    "parameters must be simple identifiers",
                ));
            }
        }
    }
    Ok(())
}

/// Extracts the typed pattern of a function parameter.
///
/// # Errors
///
/// Returns an error for a `self` receiver.
fn typed_pat(arg: &FnArg) -> syn::Result<&PatType> {
    match arg {
        FnArg::Typed(pat) => Ok(pat),
        FnArg::Receiver(_) => Err(syn::Error::new_spanned(
            arg,
            "parameters must be typed bindings, not `self`",
        )),
    }
}

/// Whether `ty` names `AttemptCtx`, optionally path-qualified.
fn is_attempt_ctx_type(ty: &Type) -> bool {
    let Type::Path(type_path) = ty else {
        return false;
    };
    type_path
        .path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == "AttemptCtx")
}

/// Whether `ty` names `Instant` or `time::Instant`.
fn is_instant_type(ty: &Type) -> bool {
    let Type::Path(type_path) = ty else {
        return false;
    };
    let segments: Vec<String> = type_path
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    matches!(segments.join("::").as_str(), "Instant" | "time::Instant")
}

/// Token lists and identifiers shared by the wrapper and the inner body.
struct SignatureParts {
    /// Parameters of the inner body, including `ctx` and `deadline`.
    body_params: Vec<TokenStream>,
    /// Parameters exposed by the public wrapper, without `ctx`.
    wrapper_params: Vec<TokenStream>,
    /// Arguments forwarded from the wrapper to the inner body.
    call_args: Vec<TokenStream>,
    /// `Copy` assertions for the forwarded arguments.
    copy_asserts: Vec<TokenStream>,
    /// Identifier of the `ctx` parameter.
    ctx_ident: Ident,
    /// Identifier of the `deadline` parameter.
    deadline_ident: Ident,
}

/// Splits the annotated function's parameters into wrapper and body forms.
///
/// # Errors
///
/// Returns an error when a parameter is not a typed binding with a simple
/// identifier, or when `ctx` and `deadline` are missing.
fn signature_parts(item: &ItemFn) -> syn::Result<SignatureParts> {
    let mut body_params = Vec::new();
    let mut wrapper_params = Vec::new();
    let mut call_args = Vec::new();
    let mut copy_asserts = Vec::new();
    let mut ctx_ident = None;
    let mut deadline_ident = None;

    for (index, arg) in item.sig.inputs.iter().enumerate() {
        let typed = typed_pat(arg)?;
        let Pat::Ident(pat_ident) = &*typed.pat else {
            return Err(syn::Error::new_spanned(
                &typed.pat,
                "parameters must be simple identifiers",
            ));
        };
        let ident = &pat_ident.ident;
        let ty = &typed.ty;
        body_params.push(quote! { #ident: #ty });
        if index == 0 {
            ctx_ident = Some(ident.clone());
            continue;
        }
        if index == 1 {
            deadline_ident = Some(ident.clone());
        }
        wrapper_params.push(quote! { #ident: #ty });
        if index > 1 {
            call_args.push(quote! { #ident });
            copy_asserts.push(quote! { __maksut_assert_copy(&#ident); });
        }
    }

    let resolved_ctx = ctx_ident.ok_or_else(|| {
        syn::Error::new_spanned(&item.sig.inputs, "first parameter must be a typed binding")
    })?;
    let resolved_deadline = deadline_ident.ok_or_else(|| {
        syn::Error::new_spanned(&item.sig.inputs, "second parameter must be a typed binding")
    })?;

    Ok(SignatureParts {
        body_params,
        wrapper_params,
        call_args,
        copy_asserts,
        ctx_ident: resolved_ctx,
        deadline_ident: resolved_deadline,
    })
}

/// Builds the expanded token stream for `#[retryable]`.
///
/// # Errors
///
/// Returns an error when the parameters cannot be split into a wrapper and a
/// body signature.
fn expand(item: &ItemFn, args: &Args) -> syn::Result<TokenStream> {
    let fn_name = &item.sig.ident;
    let body_fn = format_ident!("__maksut_retry_body_{}", fn_name);
    let attrs: Vec<&Attribute> = item.attrs.iter().collect();
    let SignatureParts {
        body_params,
        wrapper_params,
        call_args,
        copy_asserts,
        ctx_ident,
        deadline_ident,
    } = signature_parts(item)?;

    let return_ty = &item.sig.output;
    let body = &item.block;
    let plan_variant = &args.plan;
    let category = match args.category {
        Category::AtLeastOnce => quote! { Category::AtLeastOnce },
        Category::AtMostOnce => quote! { Category::AtMostOnce },
    };

    let vis = &item.vis;
    let expansion = quote! {
        async fn #body_fn(#(#body_params),*) #return_ty {
            #body
        }

        #(#attrs)*
        #vis async fn #fn_name(#(#wrapper_params),*) #return_ty {
            fn __maksut_assert_copy<T: Copy>(_: &T) {}
            #(#copy_asserts)*
            let __maksut_extension = core::sync::atomic::AtomicU64::new(0);
            crate::retry::run_with_extension(
                crate::retry::Plan::#plan_variant.settings(&crate::config::config().retry),
                #category,
                #deadline_ident,
                &__maksut_extension,
                |#ctx_ident| #body_fn(#ctx_ident, #deadline_ident #(, #call_args)*),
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
