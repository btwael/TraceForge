use convert_case::{Case, Casing};
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::{Data, DeriveInput, Error, Fields, Result};

pub(crate) fn derive_round(input: DeriveInput) -> Result<TokenStream> {
    let name = &input.ident;
    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) if !fields.named.is_empty() => &fields.named,
            _ => return Err(Error::new_spanned(name, "Round requires named fields")),
        },
        _ => return Err(Error::new_spanned(name, "Round requires a struct")),
    };

    let visibility = &input.vis;
    let dim = format_ident!("{}Dim", name);
    let mut variants = Vec::new();
    let mut generics = input.generics;
    for field in fields {
        let id = field.ident.as_ref().unwrap();
        let pascal = id.unraw().to_string().to_case(Case::Pascal);
        let mut variant = syn::parse_str::<Ident>(&pascal).map_err(|_| {
            Error::new_spanned(id, "invalid dimension name after PascalCase conversion")
        })?;
        variant.set_span(id.span());
        if variants.contains(&variant) {
            return Err(Error::new_spanned(
                id,
                format!("duplicate dimension name `{variant}`"),
            ));
        }
        variants.push(variant);
        let ty = &field.ty;
        generics
            .make_where_clause()
            .predicates
            .push(syn::parse_quote!(
                #ty: ::traceforge::ksummarization::RoundDimension
            ));
    }

    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let names = fields.iter().map(|field| &field.ident).collect::<Vec<_>>();
    let types = fields.iter().map(|field| &field.ty).collect::<Vec<_>>();
    let count = fields.len();
    let positions = 0..count;
    let dimension = quote!(::traceforge::ksummarization::RoundDimension);
    Ok(quote! {
        #[doc = concat!("Dimensions of `", stringify!(#name), "` in field order.")]
        // A protocol can use tick without ever naming one or more dimensions.
        #[allow(dead_code)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #visibility enum #dim {
            #(#[doc = stringify!(#names)] #variants,)*
        }

        impl #impl_generics ::traceforge::ksummarization::Round for #name #ty_generics #where_clause {
            type Dim = #dim;

            fn initial() -> Self {
                Self {
                    #(#names: <#types as #dimension>::from_index(0)
                        .expect("a round dimension must have an initial value"),)*
                }
            }

            fn indices(&self) -> ::std::vec::Vec<usize> {
                ::std::vec![#(<#types as #dimension>::index(self.#names)),*]
            }

            fn from_indices(indices: &[usize]) -> ::core::option::Option<Self> {
                if indices.len() != #count {
                    return ::core::option::Option::None;
                }
                ::core::option::Option::Some(Self {
                    #(#names: <#types as #dimension>::from_index(indices[#positions])?,)*
                })
            }

            fn dimensions() -> ::std::vec::Vec<::core::option::Option<usize>> {
                ::std::vec![#(<#types as #dimension>::SIZE),*]
            }

            fn dim_index(dim: Self::Dim) -> usize {
                dim as usize
            }
        }
    })
}

pub(crate) fn derive_round_dimension(input: DeriveInput) -> Result<TokenStream> {
    let name = &input.ident;
    let Data::Enum(data) = &input.data else {
        return Err(Error::new_spanned(name, "RoundDimension requires an enum"));
    };
    if data.variants.is_empty() {
        return Err(Error::new_spanned(
            name,
            "a round dimension cannot be empty",
        ));
    }
    let mut variants = Vec::new();
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(Error::new_spanned(
                variant,
                "a round dimension requires unit variants",
            ));
        }
        if let Some((_, value)) = &variant.discriminant {
            return Err(Error::new_spanned(
                value,
                "round dimensions use implicit discriminants in declaration order",
            ));
        }
        variants.push(&variant.ident);
    }

    let count = variants.len();
    let positions = 0..count;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::traceforge::ksummarization::RoundDimension for #name #ty_generics #where_clause {
            const SIZE: ::core::option::Option<usize> = ::core::option::Option::Some(#count);

            fn index(self) -> usize {
                self as usize
            }

            fn from_index(index: usize) -> ::core::option::Option<Self> {
                match index {
                    #(#positions => ::core::option::Option::Some(Self::#variants),)*
                    _ => ::core::option::Option::None,
                }
            }
        }
    })
}
