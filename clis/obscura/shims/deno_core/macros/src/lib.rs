//! `#[op2]`: turns a Rust function into an op JavaScript can call.
//!
//! `#[op2] fn op_x(..) -> R` becomes `fn op_x() -> deno_core::OpDecl`, as in
//! deno_core, with the original function nested inside it. The wrapper reads
//! each argument off the call by its Rust type, so most of deno_core's
//! argument attributes (`#[string]`, `#[buffer]`, `#[number]`) carry no
//! information here and are dropped; `#[serde]` selects JSON conversion.

use proc_macro::TokenStream;
use quote::{format_ident, quote, ToTokens};
use syn::{parse_macro_input, FnArg, ItemFn, Pat, Type};

fn is_marker(attr: &syn::Attribute) -> bool {
    ["string", "buffer", "serde", "number", "smi", "bigint", "global", "scoped", "arraybuffer", "anybuffer", "undefined"]
        .iter()
        .any(|name| attr.path().is_ident(name))
}

#[proc_macro_attribute]
pub fn op2(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut func = parse_macro_input!(item as ItemFn);
    let name = func.sig.ident.clone();
    let name_str = name.to_string();
    let vis = func.vis.clone();
    let is_async = func.sig.asyncness.is_some();

    // Attributes on the function: a result marker, or ones the op keeps (cfg, docs).
    let serde_ret = func.attrs.iter().any(|attr| attr.path().is_ident("serde"));
    func.attrs.retain(|attr| !is_marker(attr));
    let outer_attrs = std::mem::take(&mut func.attrs);

    let mut setup = Vec::new();
    let mut args = Vec::new();
    let (mut uses_scope, mut uses_state) = (false, false);
    let mut index = 0u32;
    for (position, input) in func.sig.inputs.iter_mut().enumerate() {
        let FnArg::Typed(arg) = input else {
            return syn::Error::new_spanned(input, "ops take no self").to_compile_error().into();
        };
        let serde = arg.attrs.iter().any(|attr| attr.path().is_ident("serde"));
        arg.attrs.retain(|attr| !is_marker(attr));
        if let Pat::Ident(pat) = &mut *arg.pat {
            pat.mutability = pat.mutability.take();
        }
        let ty = &*arg.ty;
        let text = ty.to_token_stream().to_string().replace(' ', "");
        let var = format_ident!("__arg{}", position);
        if text.contains("PinScope") {
            uses_scope = true;
            args.push(quote!(&mut __scope));
        } else if text == "&OpState" {
            uses_state = true;
            setup.push(quote!(let __state_ref = __state.borrow();));
            args.push(quote!(&*__state_ref));
        } else if text == "&mutOpState" {
            uses_state = true;
            setup.push(quote!(let mut __state_mut = __state.borrow_mut();));
            args.push(quote!(&mut *__state_mut));
        } else if text.starts_with("Rc<RefCell<OpState>>") {
            uses_state = true;
            args.push(quote!(__state.clone()));
        } else {
            let this = index;
            index += 1;
            if text.contains("Local<") {
                // No annotation: the type may name the op's own lifetimes.
                setup.push(quote!(let #var = ::deno_core::local_arg(__ctx, #this)?;));
                args.push(quote!(#var));
            } else if text.contains("Global<") {
                setup.push(quote!(let #var: #ty = ::deno_core::global_arg(__ctx, #this)?;));
                args.push(quote!(#var));
            } else if serde {
                setup.push(quote!(let #var: #ty = ::deno_core::serde_arg(__ctx, #this)?;));
                args.push(quote!(#var));
            } else if let Type::Reference(reference) = ty {
                // `&str` and `&[u8]`: read an owned copy and lend it.
                let owned = match text.as_str() {
                    "&str" => quote!(::std::string::String),
                    "&[u8]" | "&mut[u8]" => quote!(::std::vec::Vec<u8>),
                    _ => return syn::Error::new_spanned(ty, "unsupported op argument").to_compile_error().into(),
                };
                let mutability = &reference.mutability;
                setup.push(quote!(let #mutability #var: #owned = ::deno_core::FromOpArg::from_arg(__ctx, #this)?;));
                args.push(quote!(& #mutability #var));
            } else {
                setup.push(quote!(let #var: #ty = ::deno_core::FromOpArg::from_arg(__ctx, #this)?;));
                args.push(quote!(#var));
            }
        }
    }

    // `#[serde]` on a fallible op converts its success value.
    let returns_result = matches!(&func.sig.output, syn::ReturnType::Type(_, ty) if ty.to_token_stream().to_string().starts_with("Result"));
    let wrap = match (serde_ret, returns_result) {
        (false, _) => quote!(::std::convert::identity),
        (true, false) => quote!(::deno_core::SerdeRet),
        (true, true) => quote!((|result: ::core::result::Result<_, _>| result.map(::deno_core::SerdeRet))),
    };
    let body = if is_async {
        quote! {
            let __future = #name(#(#args),*);
            __ctx.spawn(async move { #wrap(__future.await) })
        }
    } else {
        quote! {
            let __result = #name(#(#args),*);
            ::deno_core::IntoOpRet::into_ret(#wrap(__result))
        }
    };

    // Only what this op uses, so the expansion compiles without warnings.
    let scope = uses_scope.then(|| quote!(let mut __scope = ::deno_core::v8::PinnedRef::callback();));
    let state = uses_state.then(|| quote!(let __state = __ctx.state.clone();));
    let ctx = if index > 0 || uses_state || is_async { quote!(__ctx) } else { quote!(_ctx) };

    quote! {
        #(#outer_attrs)*
        #vis fn #name() -> ::deno_core::OpDecl {
            #func
            fn __call(#ctx: &mut ::deno_core::OpCtx) -> ::deno_core::OpResult {
                #scope
                #state
                #(#setup)*
                #body
            }
            ::deno_core::OpDecl { name: #name_str, is_async: #is_async, call: __call }
        }
    }
    .into()
}
