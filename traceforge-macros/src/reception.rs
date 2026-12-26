use convert_case::{Case, Casing};
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::{
    BinOp, Error, Expr, FnArg, GenericParam, ItemFn, Lit, Member, Pat, Result, ReturnType, Stmt,
    Type, UnOp,
};

fn named(ty: &Type) -> Option<&Ident> {
    match ty {
        Type::Path(path) if path.qself.is_none() => path.path.get_ident(),
        _ => None,
    }
}

fn argument(arg: &FnArg) -> Result<(&Ident, &Ident)> {
    if let FnArg::Typed(arg) = arg {
        if let (Pat::Ident(pat), Some(ty)) = (&*arg.pat, named(&arg.ty)) {
            if pat.by_ref.is_none() && pat.mutability.is_none() && pat.subpat.is_none() {
                return Ok((&pat.ident, ty));
            }
        }
    }
    Err(Error::new_spanned(
        arg,
        "expected a named argument like `local: LeaderRound`",
    ))
}

pub(crate) fn expand(function: ItemFn) -> Result<TokenStream> {
    let sig = &function.sig;
    if sig.inputs.len() != 2
        || sig.constness.is_some()
        || sig.asyncness.is_some()
        || sig.unsafety.is_some()
        || sig.abi.is_some()
        || sig.variadic.is_some()
        || !matches!(&sig.output, ReturnType::Type(_, ty) if named(ty).is_some_and(|id| id == "bool"))
    {
        return Err(Error::new_spanned(
            sig,
            "expected `fn name(local: R, remote: R) -> bool`",
        ));
    }
    let (local, round) = argument(&sig.inputs[0])?;
    let (remote, other) = argument(&sig.inputs[1])?;
    if round != other {
        return Err(Error::new_spanned(
            other,
            "both arguments must use the same round type",
        ));
    }
    let generics = &sig.generics;
    for param in &generics.params {
        if !matches!(param, GenericParam::Const(c) if named(&c.ty).is_some_and(|id| id == "bool")) {
            return Err(Error::new_spanned(
                param,
                "only `const NAME: bool` parameters are supported",
            ));
        }
    }
    let [Stmt::Expr(expr, None)] = &function.block.stmts[..] else {
        return Err(Error::new_spanned(
            &function.block,
            "expected a single boolean expression",
        ));
    };
    let symbolic = Predicate {
        local,
        remote,
        dim: format_ident!("{}Dim", round),
    }
    .boolean(expr)?;
    let name = &sig.ident;
    let policy = format_ident!("{}_policy", name);
    let vis = &function.vis;
    let (_, args, bounds) = generics.split_for_impl();
    let call = args.as_turbofish();
    Ok(quote! {
        #function

        #[doc = concat!("Concrete and symbolic reception policy for `", stringify!(#name), "`.")]
        #vis fn #policy #generics () -> ::traceforge::ksummarization::Reception<#round> #bounds {
            ::traceforge::ksummarization::Reception::new(#name #call, |#local, #remote| #symbolic)
        }
    })
}

struct Predicate<'a> {
    local: &'a Ident,
    remote: &'a Ident,
    dim: Ident,
}

fn unparen(mut expr: &Expr) -> &Expr {
    while let Expr::Paren(p) = expr {
        expr = &p.expr;
    }
    expr
}

impl Predicate<'_> {
    fn is_round(&self, expr: &Expr) -> bool {
        matches!(unparen(expr), Expr::Path(p) if p.path.is_ident(self.local) || p.path.is_ident(self.remote))
    }

    fn boolean(&self, expr: &Expr) -> Result<TokenStream> {
        let expr = unparen(expr);
        match expr {
            Expr::Path(_)
            | Expr::Lit(syn::ExprLit {
                lit: Lit::Bool(_), ..
            }) => Ok(quote!(::traceforge::symbolic::bool_val(#expr))),
            Expr::Unary(e) if matches!(e.op, UnOp::Not(_)) => {
                let inner = self.boolean(&e.expr)?;
                Ok(quote!((#inner).not()))
            }
            Expr::Binary(e) => self.binary(e),
            _ => Err(Error::new_spanned(
                expr,
                "expected a round comparison or boolean expression",
            )),
        }
    }

    fn binary(&self, e: &syn::ExprBinary) -> Result<TokenStream> {
        let method = match e.op {
            BinOp::And(_) => quote!(and),
            BinOp::Or(_) => quote!(or),
            BinOp::Eq(_) | BinOp::Ne(_) => quote!(equals),
            BinOp::Lt(_) => quote!(lt),
            BinOp::Le(_) => quote!(le),
            BinOp::Gt(_) => quote!(gt),
            BinOp::Ge(_) => quote!(ge),
            _ => {
                return Err(Error::new_spanned(
                    e.op,
                    "expected a comparison, `&&` or `||`",
                ))
            }
        };
        let (left, right) = (unparen(&e.left), unparen(&e.right));
        let (lhs, rhs) = if self.is_round(left) && self.is_round(right) {
            // SymRound handles whole-round lexicographic comparisons.
            (quote!(#left), quote!(#right))
        } else if matches!(left, Expr::Field(_)) || matches!(right, Expr::Field(_)) {
            (self.coordinate(left)?, self.coordinate(right)?)
        } else if matches!(
            e.op,
            BinOp::And(_) | BinOp::Or(_) | BinOp::Eq(_) | BinOp::Ne(_)
        ) {
            (self.boolean(left)?, self.boolean(right)?)
        } else {
            return Err(Error::new_spanned(
                e,
                "compare two rounds or compare a named round field",
            ));
        };
        let result = quote!((#lhs).#method(#rhs));
        Ok(if matches!(e.op, BinOp::Ne(_)) {
            quote!((#result).not())
        } else {
            result
        })
    }

    fn coordinate(&self, expr: &Expr) -> Result<TokenStream> {
        match expr {
            Expr::Field(field) if self.is_round(&field.base) => {
                let Member::Named(name) = &field.member else {
                    return Err(Error::new_spanned(field, "expected a named round field"));
                };
                let base = unparen(&field.base);
                let dim = &self.dim;
                let pascal = name.unraw().to_string().to_case(Case::Pascal);
                let variant = syn::parse_str::<Ident>(&pascal)
                    .map_err(|_| Error::new_spanned(name, "invalid dimension name"))?;
                Ok(quote!(#base.coord(#dim::#variant)))
            }
            Expr::Lit(syn::ExprLit {
                lit: Lit::Int(n), ..
            }) => {
                let value = n.base10_parse::<i64>()?;
                Ok(quote!(::traceforge::symbolic::int_val(#value)))
            }
            Expr::Path(_) if !self.is_round(expr) => Ok(quote! {
                ::traceforge::symbolic::int_val(
                    <i64 as ::core::convert::TryFrom<usize>>::try_from(
                        ::traceforge::ksummarization::RoundDimension::index(#expr)
                    ).expect("round constant exceeds the symbolic integer range")
                )
            }),
            _ => Err(Error::new_spanned(
                expr,
                "expected a round field, integer literal or dimension constant",
            )),
        }
    }
}
