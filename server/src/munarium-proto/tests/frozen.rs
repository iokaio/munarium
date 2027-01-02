// SPDX-License-Identifier: Apache-2.0
use prost::Message;
use prost_types::FileDescriptorSet;
use std::collections::BTreeSet;

// Compare the compiled RPCs, independent of file layout, comments and declaration order.
// The baseline is the 1.6 contract. Regenerating the API must never update it.
fn typed_methods(files: &FileDescriptorSet) -> BTreeSet<String> {
    let mut methods = BTreeSet::new();
    for file in &files.file {
        if file.package() != "mmp.v1" {
            continue;
        }
        for service in &file.service {
            if service.name() == "ServerApiService" {
                continue;
            }
            for method in &service.method {
                let input = if method.client_streaming() {
                    "stream "
                } else {
                    ""
                };
                let output = if method.server_streaming() {
                    "stream "
                } else {
                    ""
                };
                methods.insert(format!(
                    "{}/{} {input}{} -> {output}{}",
                    service.name(),
                    method.name(),
                    method.input_type(),
                    method.output_type()
                ));
            }
        }
    }
    methods
}

#[test]
fn typed_grpc_methods_are_frozen() {
    let files = FileDescriptorSet::decode(munarium_proto::FILE_DESCRIPTOR_SET).unwrap();
    let actual = typed_methods(&files);
    let expected: BTreeSet<_> = include_str!("frozen.txt")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(expected.len(), 49);
    let added: Vec<_> = actual.difference(&expected).collect();
    let missing: Vec<_> = expected.difference(&actual).collect();
    assert!(
        added.is_empty() && missing.is_empty(),
        "Add new RPCs to ServerApiService. Added {added:?}, missing {missing:?}"
    );
}
