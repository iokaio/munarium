// SPDX-License-Identifier: Apache-2.0
//! Blocking binding of the generated Rust client. mmctl keeps its existing
//! authentication, body handling and error reporting, including eval's HTTP 424.
use reqwest::{blocking::RequestBuilder, Method, Url};

pub(super) struct ServerApiClient;

pub(super) struct Operation<'a> {
    pub method: Method,
    segments: Vec<&'a str>,
    pub media: &'static str,
}

// The SDK and CLI are built from separate source packages. The generator
// emits the same operation tuples for both and names the path arguments here.
macro_rules! operation {
    ($name:ident($($param:ident),*), $rpc:literal, $verb:literal, $path:literal, $media:literal) => {
        #[doc = concat!($rpc, " (", $verb, " ", $path, ")")]
        pub(crate) fn $name<'a>($($param: &'a str),*) -> Operation<'a> {
            Operation::new($verb, $path, $media, &[$((stringify!($param), $param)),*])
        }
    };
}

#[path = "server_api_generated.rs"]
#[rustfmt::skip]
#[allow(dead_code)] // The client covers the full API. The CLI uses a subset.
mod generated;

impl<'a> Operation<'a> {
    fn new(
        verb: &str,
        path: &'static str,
        media: &'static str,
        params: &[(&str, &'a str)],
    ) -> Self {
        let method = Method::from_bytes(verb.as_bytes())
            .unwrap_or_else(|_| crate::die("invalid Server method"));
        let segments = path
            .trim_start_matches('/')
            .split('/')
            .map(
                |part| match part.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                    Some(key) => params
                        .iter()
                        .find(|(name, _)| *name == key)
                        .map(|(_, value)| *value)
                        .unwrap_or_else(|| crate::die("missing path parameter")),
                    None => part,
                },
            )
            .collect();
        Self {
            method,
            segments,
            media,
        }
    }

    pub fn request(self) -> RequestBuilder {
        self.with_query("")
    }

    pub fn with_query(self, query: &str) -> RequestBuilder {
        let url = format!("{}/{}{query}", crate::base(), self.segments.join("/"));
        crate::auth(crate::client().request(self.method, url))
    }

    pub fn yaml(self, body: String) -> RequestBuilder {
        let media = self.media;
        self.request().header("content-type", media).body(body)
    }

    // The inference, collection and evaluation commands treat each argument
    // as one URL segment, even when it contains a slash or a question mark.
    pub fn url(&self, mut base: Url) -> Result<Url, &'static str> {
        base.path_segments_mut()
            .map_err(|_| "MUNARIUMCTL_URL must have an HTTP(S) base")?
            .pop_if_empty()
            .extend(&self.segments);
        Ok(base)
    }
}
