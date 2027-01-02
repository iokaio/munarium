-- SPDX-License-Identifier: Apache-2.0
-- What a stored vocabulary was generated from: its corpus fingerprint, the
-- number of documents, and digests of the sampled documents and of the rules.
-- It counts only while its fingerprint is that of the vocabulary, since older
-- Servers replace the vocabulary and leave this column as it is. NULL means
-- unknown. Without it, every change of a document starts a generation.
ALTER TABLE collection_vocabularies ADD COLUMN generated_from JSONB;
