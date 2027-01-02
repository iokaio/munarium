from munarium_client._proto.mmp.v1 import common_pb2 as _common_pb2
from google.protobuf.internal import containers as _containers
from google.protobuf import descriptor as _descriptor
from google.protobuf import message as _message
from collections.abc import Iterable as _Iterable, Mapping as _Mapping
from typing import ClassVar as _ClassVar, Optional as _Optional, Union as _Union

DESCRIPTOR: _descriptor.FileDescriptor

class CreateSessionRequest(_message.Message):
    __slots__ = ("runbook_name",)
    RUNBOOK_NAME_FIELD_NUMBER: _ClassVar[int]
    runbook_name: str
    def __init__(self, runbook_name: _Optional[str] = ...) -> None: ...

class CreateSessionResponse(_message.Message):
    __slots__ = ("session_id", "runbook_ref", "permitted_collections")
    SESSION_ID_FIELD_NUMBER: _ClassVar[int]
    RUNBOOK_REF_FIELD_NUMBER: _ClassVar[int]
    PERMITTED_COLLECTIONS_FIELD_NUMBER: _ClassVar[int]
    session_id: str
    runbook_ref: str
    permitted_collections: _containers.RepeatedScalarFieldContainer[str]
    def __init__(self, session_id: _Optional[str] = ..., runbook_ref: _Optional[str] = ..., permitted_collections: _Optional[_Iterable[str]] = ...) -> None: ...

class SessionModelOverride(_message.Message):
    __slots__ = ("provider", "model", "tier")
    PROVIDER_FIELD_NUMBER: _ClassVar[int]
    MODEL_FIELD_NUMBER: _ClassVar[int]
    TIER_FIELD_NUMBER: _ClassVar[int]
    provider: str
    model: str
    tier: str
    def __init__(self, provider: _Optional[str] = ..., model: _Optional[str] = ..., tier: _Optional[str] = ...) -> None: ...

class TurnRequest(_message.Message):
    __slots__ = ("decline_certified", "session_id", "query", "top_k", "complete", "model_override", "research_profile", "collection_availability", "filter_json")
    DECLINE_CERTIFIED_FIELD_NUMBER: _ClassVar[int]
    SESSION_ID_FIELD_NUMBER: _ClassVar[int]
    QUERY_FIELD_NUMBER: _ClassVar[int]
    TOP_K_FIELD_NUMBER: _ClassVar[int]
    COMPLETE_FIELD_NUMBER: _ClassVar[int]
    MODEL_OVERRIDE_FIELD_NUMBER: _ClassVar[int]
    RESEARCH_PROFILE_FIELD_NUMBER: _ClassVar[int]
    COLLECTION_AVAILABILITY_FIELD_NUMBER: _ClassVar[int]
    FILTER_JSON_FIELD_NUMBER: _ClassVar[int]
    decline_certified: bool
    session_id: str
    query: str
    top_k: int
    complete: bool
    model_override: SessionModelOverride
    research_profile: str
    collection_availability: str
    filter_json: str
    def __init__(self, decline_certified: _Optional[bool] = ..., session_id: _Optional[str] = ..., query: _Optional[str] = ..., top_k: _Optional[int] = ..., complete: _Optional[bool] = ..., model_override: _Optional[_Union[SessionModelOverride, _Mapping]] = ..., research_profile: _Optional[str] = ..., collection_availability: _Optional[str] = ..., filter_json: _Optional[str] = ...) -> None: ...

class TurnHit(_message.Message):
    __slots__ = ("collection", "chunk_id", "source_id", "source_path", "source_content_hash", "text", "score")
    COLLECTION_FIELD_NUMBER: _ClassVar[int]
    CHUNK_ID_FIELD_NUMBER: _ClassVar[int]
    SOURCE_ID_FIELD_NUMBER: _ClassVar[int]
    SOURCE_PATH_FIELD_NUMBER: _ClassVar[int]
    SOURCE_CONTENT_HASH_FIELD_NUMBER: _ClassVar[int]
    TEXT_FIELD_NUMBER: _ClassVar[int]
    SCORE_FIELD_NUMBER: _ClassVar[int]
    collection: str
    chunk_id: str
    source_id: str
    source_path: str
    source_content_hash: str
    text: str
    score: float
    def __init__(self, collection: _Optional[str] = ..., chunk_id: _Optional[str] = ..., source_id: _Optional[str] = ..., source_path: _Optional[str] = ..., source_content_hash: _Optional[str] = ..., text: _Optional[str] = ..., score: _Optional[float] = ...) -> None: ...

class CollectionEnvelope(_message.Message):
    __slots__ = ("filter_json", "collection", "envelope")
    FILTER_JSON_FIELD_NUMBER: _ClassVar[int]
    COLLECTION_FIELD_NUMBER: _ClassVar[int]
    ENVELOPE_FIELD_NUMBER: _ClassVar[int]
    filter_json: str
    collection: str
    envelope: _common_pb2.ProvenanceEnvelope
    def __init__(self, filter_json: _Optional[str] = ..., collection: _Optional[str] = ..., envelope: _Optional[_Union[_common_pb2.ProvenanceEnvelope, _Mapping]] = ...) -> None: ...

class TurnVerification(_message.Message):
    __slots__ = ("checks", "retries", "first_pass_violations", "violations")
    CHECKS_FIELD_NUMBER: _ClassVar[int]
    RETRIES_FIELD_NUMBER: _ClassVar[int]
    FIRST_PASS_VIOLATIONS_FIELD_NUMBER: _ClassVar[int]
    VIOLATIONS_FIELD_NUMBER: _ClassVar[int]
    checks: _containers.RepeatedScalarFieldContainer[str]
    retries: int
    first_pass_violations: _containers.RepeatedScalarFieldContainer[str]
    violations: _containers.RepeatedScalarFieldContainer[str]
    def __init__(self, checks: _Optional[_Iterable[str]] = ..., retries: _Optional[int] = ..., first_pass_violations: _Optional[_Iterable[str]] = ..., violations: _Optional[_Iterable[str]] = ...) -> None: ...

class StatementLimits(_message.Message):
    __slots__ = ("weak", "supported")
    WEAK_FIELD_NUMBER: _ClassVar[int]
    SUPPORTED_FIELD_NUMBER: _ClassVar[int]
    weak: float
    supported: float
    def __init__(self, weak: _Optional[float] = ..., supported: _Optional[float] = ...) -> None: ...

class StatementResult(_message.Message):
    __slots__ = ("start", "end", "result", "passages", "reason", "model_revision", "limits")
    START_FIELD_NUMBER: _ClassVar[int]
    END_FIELD_NUMBER: _ClassVar[int]
    RESULT_FIELD_NUMBER: _ClassVar[int]
    PASSAGES_FIELD_NUMBER: _ClassVar[int]
    REASON_FIELD_NUMBER: _ClassVar[int]
    MODEL_REVISION_FIELD_NUMBER: _ClassVar[int]
    LIMITS_FIELD_NUMBER: _ClassVar[int]
    start: int
    end: int
    result: str
    passages: int
    reason: str
    model_revision: str
    limits: StatementLimits
    def __init__(self, start: _Optional[int] = ..., end: _Optional[int] = ..., result: _Optional[str] = ..., passages: _Optional[int] = ..., reason: _Optional[str] = ..., model_revision: _Optional[str] = ..., limits: _Optional[_Union[StatementLimits, _Mapping]] = ...) -> None: ...

class StatementSupport(_message.Message):
    __slots__ = ("mode", "refused", "supported", "weak", "unsupported", "not_checked", "not_statement", "results")
    MODE_FIELD_NUMBER: _ClassVar[int]
    REFUSED_FIELD_NUMBER: _ClassVar[int]
    SUPPORTED_FIELD_NUMBER: _ClassVar[int]
    WEAK_FIELD_NUMBER: _ClassVar[int]
    UNSUPPORTED_FIELD_NUMBER: _ClassVar[int]
    NOT_CHECKED_FIELD_NUMBER: _ClassVar[int]
    NOT_STATEMENT_FIELD_NUMBER: _ClassVar[int]
    RESULTS_FIELD_NUMBER: _ClassVar[int]
    mode: str
    refused: bool
    supported: int
    weak: int
    unsupported: int
    not_checked: int
    not_statement: int
    results: _containers.RepeatedCompositeFieldContainer[StatementResult]
    def __init__(self, mode: _Optional[str] = ..., refused: _Optional[bool] = ..., supported: _Optional[int] = ..., weak: _Optional[int] = ..., unsupported: _Optional[int] = ..., not_checked: _Optional[int] = ..., not_statement: _Optional[int] = ..., results: _Optional[_Iterable[_Union[StatementResult, _Mapping]]] = ...) -> None: ...

class CollectionCitation(_message.Message):
    __slots__ = ("collection", "chunk_id", "index_version")
    COLLECTION_FIELD_NUMBER: _ClassVar[int]
    CHUNK_ID_FIELD_NUMBER: _ClassVar[int]
    INDEX_VERSION_FIELD_NUMBER: _ClassVar[int]
    collection: str
    chunk_id: str
    index_version: str
    def __init__(self, collection: _Optional[str] = ..., chunk_id: _Optional[str] = ..., index_version: _Optional[str] = ...) -> None: ...

class AttributedStatement(_message.Message):
    __slots__ = ("start", "end", "uncited", "citations")
    START_FIELD_NUMBER: _ClassVar[int]
    END_FIELD_NUMBER: _ClassVar[int]
    UNCITED_FIELD_NUMBER: _ClassVar[int]
    CITATIONS_FIELD_NUMBER: _ClassVar[int]
    start: int
    end: int
    uncited: bool
    citations: _containers.RepeatedCompositeFieldContainer[CollectionCitation]
    def __init__(self, start: _Optional[int] = ..., end: _Optional[int] = ..., uncited: _Optional[bool] = ..., citations: _Optional[_Iterable[_Union[CollectionCitation, _Mapping]]] = ...) -> None: ...

class ConflictSide(_message.Message):
    __slots__ = ("collection", "chunk_id", "index_version", "quote")
    COLLECTION_FIELD_NUMBER: _ClassVar[int]
    CHUNK_ID_FIELD_NUMBER: _ClassVar[int]
    INDEX_VERSION_FIELD_NUMBER: _ClassVar[int]
    QUOTE_FIELD_NUMBER: _ClassVar[int]
    collection: str
    chunk_id: str
    index_version: str
    quote: str
    def __init__(self, collection: _Optional[str] = ..., chunk_id: _Optional[str] = ..., index_version: _Optional[str] = ..., quote: _Optional[str] = ...) -> None: ...

class CollectionConflict(_message.Message):
    __slots__ = ("left", "right")
    LEFT_FIELD_NUMBER: _ClassVar[int]
    RIGHT_FIELD_NUMBER: _ClassVar[int]
    left: ConflictSide
    right: ConflictSide
    def __init__(self, left: _Optional[_Union[ConflictSide, _Mapping]] = ..., right: _Optional[_Union[ConflictSide, _Mapping]] = ...) -> None: ...

class MultiCollection(_message.Message):
    __slots__ = ("compared", "not_searched", "partial", "exhaustive", "unverified", "statements", "conflicts")
    COMPARED_FIELD_NUMBER: _ClassVar[int]
    NOT_SEARCHED_FIELD_NUMBER: _ClassVar[int]
    PARTIAL_FIELD_NUMBER: _ClassVar[int]
    EXHAUSTIVE_FIELD_NUMBER: _ClassVar[int]
    UNVERIFIED_FIELD_NUMBER: _ClassVar[int]
    STATEMENTS_FIELD_NUMBER: _ClassVar[int]
    CONFLICTS_FIELD_NUMBER: _ClassVar[int]
    compared: _containers.RepeatedScalarFieldContainer[str]
    not_searched: _containers.RepeatedScalarFieldContainer[str]
    partial: bool
    exhaustive: bool
    unverified: int
    statements: _containers.RepeatedCompositeFieldContainer[AttributedStatement]
    conflicts: _containers.RepeatedCompositeFieldContainer[CollectionConflict]
    def __init__(self, compared: _Optional[_Iterable[str]] = ..., not_searched: _Optional[_Iterable[str]] = ..., partial: _Optional[bool] = ..., exhaustive: _Optional[bool] = ..., unverified: _Optional[int] = ..., statements: _Optional[_Iterable[_Union[AttributedStatement, _Mapping]]] = ..., conflicts: _Optional[_Iterable[_Union[CollectionConflict, _Mapping]]] = ...) -> None: ...

class ModelContext(_message.Message):
    __slots__ = ("window", "window_tokens", "estimate", "passages_sent", "passages_omitted", "reserved_output_tokens")
    WINDOW_FIELD_NUMBER: _ClassVar[int]
    WINDOW_TOKENS_FIELD_NUMBER: _ClassVar[int]
    ESTIMATE_FIELD_NUMBER: _ClassVar[int]
    PASSAGES_SENT_FIELD_NUMBER: _ClassVar[int]
    PASSAGES_OMITTED_FIELD_NUMBER: _ClassVar[int]
    RESERVED_OUTPUT_TOKENS_FIELD_NUMBER: _ClassVar[int]
    window: str
    window_tokens: int
    estimate: str
    passages_sent: int
    passages_omitted: int
    reserved_output_tokens: int
    def __init__(self, window: _Optional[str] = ..., window_tokens: _Optional[int] = ..., estimate: _Optional[str] = ..., passages_sent: _Optional[int] = ..., passages_omitted: _Optional[int] = ..., reserved_output_tokens: _Optional[int] = ...) -> None: ...

class Certification(_message.Message):
    __slots__ = ("id", "reviewed_at")
    ID_FIELD_NUMBER: _ClassVar[int]
    REVIEWED_AT_FIELD_NUMBER: _ClassVar[int]
    id: int
    reviewed_at: str
    def __init__(self, id: _Optional[int] = ..., reviewed_at: _Optional[str] = ...) -> None: ...

class TurnCompletion(_message.Message):
    __slots__ = ("certification", "provider", "model", "was_override", "text", "input_tokens", "output_tokens", "statement_support", "multi_collection", "model_context", "verification")
    CERTIFICATION_FIELD_NUMBER: _ClassVar[int]
    PROVIDER_FIELD_NUMBER: _ClassVar[int]
    MODEL_FIELD_NUMBER: _ClassVar[int]
    WAS_OVERRIDE_FIELD_NUMBER: _ClassVar[int]
    TEXT_FIELD_NUMBER: _ClassVar[int]
    INPUT_TOKENS_FIELD_NUMBER: _ClassVar[int]
    OUTPUT_TOKENS_FIELD_NUMBER: _ClassVar[int]
    STATEMENT_SUPPORT_FIELD_NUMBER: _ClassVar[int]
    MULTI_COLLECTION_FIELD_NUMBER: _ClassVar[int]
    MODEL_CONTEXT_FIELD_NUMBER: _ClassVar[int]
    VERIFICATION_FIELD_NUMBER: _ClassVar[int]
    certification: Certification
    provider: str
    model: str
    was_override: bool
    text: str
    input_tokens: int
    output_tokens: int
    statement_support: StatementSupport
    multi_collection: MultiCollection
    model_context: ModelContext
    verification: TurnVerification
    def __init__(self, certification: _Optional[_Union[Certification, _Mapping]] = ..., provider: _Optional[str] = ..., model: _Optional[str] = ..., was_override: _Optional[bool] = ..., text: _Optional[str] = ..., input_tokens: _Optional[int] = ..., output_tokens: _Optional[int] = ..., statement_support: _Optional[_Union[StatementSupport, _Mapping]] = ..., multi_collection: _Optional[_Union[MultiCollection, _Mapping]] = ..., model_context: _Optional[_Union[ModelContext, _Mapping]] = ..., verification: _Optional[_Union[TurnVerification, _Mapping]] = ...) -> None: ...

class TurnResponse(_message.Message):
    __slots__ = ("session_id", "ordinal", "collections_searched", "skipped", "hits", "envelopes", "completion", "hierarchy", "coverage", "filter_json", "documents_without_metadata_left_out", "shortened_stages")
    SESSION_ID_FIELD_NUMBER: _ClassVar[int]
    ORDINAL_FIELD_NUMBER: _ClassVar[int]
    COLLECTIONS_SEARCHED_FIELD_NUMBER: _ClassVar[int]
    SKIPPED_FIELD_NUMBER: _ClassVar[int]
    HITS_FIELD_NUMBER: _ClassVar[int]
    ENVELOPES_FIELD_NUMBER: _ClassVar[int]
    COMPLETION_FIELD_NUMBER: _ClassVar[int]
    HIERARCHY_FIELD_NUMBER: _ClassVar[int]
    COVERAGE_FIELD_NUMBER: _ClassVar[int]
    FILTER_JSON_FIELD_NUMBER: _ClassVar[int]
    DOCUMENTS_WITHOUT_METADATA_LEFT_OUT_FIELD_NUMBER: _ClassVar[int]
    SHORTENED_STAGES_FIELD_NUMBER: _ClassVar[int]
    session_id: str
    ordinal: int
    collections_searched: _containers.RepeatedScalarFieldContainer[str]
    skipped: _containers.RepeatedScalarFieldContainer[str]
    hits: _containers.RepeatedCompositeFieldContainer[TurnHit]
    envelopes: _containers.RepeatedCompositeFieldContainer[CollectionEnvelope]
    completion: TurnCompletion
    hierarchy: EvidenceHierarchyDecision
    coverage: TurnCoverage
    filter_json: str
    documents_without_metadata_left_out: bool
    shortened_stages: _containers.RepeatedScalarFieldContainer[str]
    def __init__(self, session_id: _Optional[str] = ..., ordinal: _Optional[int] = ..., collections_searched: _Optional[_Iterable[str]] = ..., skipped: _Optional[_Iterable[str]] = ..., hits: _Optional[_Iterable[_Union[TurnHit, _Mapping]]] = ..., envelopes: _Optional[_Iterable[_Union[CollectionEnvelope, _Mapping]]] = ..., completion: _Optional[_Union[TurnCompletion, _Mapping]] = ..., hierarchy: _Optional[_Union[EvidenceHierarchyDecision, _Mapping]] = ..., coverage: _Optional[_Union[TurnCoverage, _Mapping]] = ..., filter_json: _Optional[str] = ..., documents_without_metadata_left_out: _Optional[bool] = ..., shortened_stages: _Optional[_Iterable[str]] = ...) -> None: ...

class CollectionOutcome(_message.Message):
    __slots__ = ("collection", "layer", "stage", "outcome", "hits", "reason")
    COLLECTION_FIELD_NUMBER: _ClassVar[int]
    LAYER_FIELD_NUMBER: _ClassVar[int]
    STAGE_FIELD_NUMBER: _ClassVar[int]
    OUTCOME_FIELD_NUMBER: _ClassVar[int]
    HITS_FIELD_NUMBER: _ClassVar[int]
    REASON_FIELD_NUMBER: _ClassVar[int]
    collection: str
    layer: str
    stage: str
    outcome: str
    hits: int
    reason: str
    def __init__(self, collection: _Optional[str] = ..., layer: _Optional[str] = ..., stage: _Optional[str] = ..., outcome: _Optional[str] = ..., hits: _Optional[int] = ..., reason: _Optional[str] = ...) -> None: ...

class TurnCoverage(_message.Message):
    __slots__ = ("policy", "complete", "members", "withheld_claims")
    POLICY_FIELD_NUMBER: _ClassVar[int]
    COMPLETE_FIELD_NUMBER: _ClassVar[int]
    MEMBERS_FIELD_NUMBER: _ClassVar[int]
    WITHHELD_CLAIMS_FIELD_NUMBER: _ClassVar[int]
    policy: str
    complete: bool
    members: _containers.RepeatedCompositeFieldContainer[CollectionOutcome]
    withheld_claims: _containers.RepeatedScalarFieldContainer[str]
    def __init__(self, policy: _Optional[str] = ..., complete: _Optional[bool] = ..., members: _Optional[_Iterable[_Union[CollectionOutcome, _Mapping]]] = ..., withheld_claims: _Optional[_Iterable[str]] = ...) -> None: ...

class LayerOutcome(_message.Message):
    __slots__ = ("layer", "role", "requirement", "block", "evidence_id", "supports_completeness", "refusal_code", "elapsed_ms", "truncated")
    LAYER_FIELD_NUMBER: _ClassVar[int]
    ROLE_FIELD_NUMBER: _ClassVar[int]
    REQUIREMENT_FIELD_NUMBER: _ClassVar[int]
    BLOCK_FIELD_NUMBER: _ClassVar[int]
    EVIDENCE_ID_FIELD_NUMBER: _ClassVar[int]
    SUPPORTS_COMPLETENESS_FIELD_NUMBER: _ClassVar[int]
    REFUSAL_CODE_FIELD_NUMBER: _ClassVar[int]
    ELAPSED_MS_FIELD_NUMBER: _ClassVar[int]
    TRUNCATED_FIELD_NUMBER: _ClassVar[int]
    layer: str
    role: str
    requirement: str
    block: str
    evidence_id: str
    supports_completeness: bool
    refusal_code: str
    elapsed_ms: int
    truncated: bool
    def __init__(self, layer: _Optional[str] = ..., role: _Optional[str] = ..., requirement: _Optional[str] = ..., block: _Optional[str] = ..., evidence_id: _Optional[str] = ..., supports_completeness: _Optional[bool] = ..., refusal_code: _Optional[str] = ..., elapsed_ms: _Optional[int] = ..., truncated: _Optional[bool] = ...) -> None: ...

class EvidenceHierarchyDecision(_message.Message):
    __slots__ = ("profile", "intent_kind", "intent_explicit", "layers", "completeness_available", "disclosed_conflicts", "conflicts_policy")
    PROFILE_FIELD_NUMBER: _ClassVar[int]
    INTENT_KIND_FIELD_NUMBER: _ClassVar[int]
    INTENT_EXPLICIT_FIELD_NUMBER: _ClassVar[int]
    LAYERS_FIELD_NUMBER: _ClassVar[int]
    COMPLETENESS_AVAILABLE_FIELD_NUMBER: _ClassVar[int]
    DISCLOSED_CONFLICTS_FIELD_NUMBER: _ClassVar[int]
    CONFLICTS_POLICY_FIELD_NUMBER: _ClassVar[int]
    profile: str
    intent_kind: str
    intent_explicit: bool
    layers: _containers.RepeatedCompositeFieldContainer[LayerOutcome]
    completeness_available: bool
    disclosed_conflicts: int
    conflicts_policy: str
    def __init__(self, profile: _Optional[str] = ..., intent_kind: _Optional[str] = ..., intent_explicit: _Optional[bool] = ..., layers: _Optional[_Iterable[_Union[LayerOutcome, _Mapping]]] = ..., completeness_available: _Optional[bool] = ..., disclosed_conflicts: _Optional[int] = ..., conflicts_policy: _Optional[str] = ...) -> None: ...

class GetSessionRequest(_message.Message):
    __slots__ = ("session_id",)
    SESSION_ID_FIELD_NUMBER: _ClassVar[int]
    session_id: str
    def __init__(self, session_id: _Optional[str] = ...) -> None: ...

class SessionTurn(_message.Message):
    __slots__ = ("ordinal", "query", "collections_searched", "hits_json", "envelope_json", "completion_json", "created_at", "skipped_json")
    ORDINAL_FIELD_NUMBER: _ClassVar[int]
    QUERY_FIELD_NUMBER: _ClassVar[int]
    COLLECTIONS_SEARCHED_FIELD_NUMBER: _ClassVar[int]
    HITS_JSON_FIELD_NUMBER: _ClassVar[int]
    ENVELOPE_JSON_FIELD_NUMBER: _ClassVar[int]
    COMPLETION_JSON_FIELD_NUMBER: _ClassVar[int]
    CREATED_AT_FIELD_NUMBER: _ClassVar[int]
    SKIPPED_JSON_FIELD_NUMBER: _ClassVar[int]
    ordinal: int
    query: str
    collections_searched: _containers.RepeatedScalarFieldContainer[str]
    hits_json: str
    envelope_json: str
    completion_json: str
    created_at: str
    skipped_json: str
    def __init__(self, ordinal: _Optional[int] = ..., query: _Optional[str] = ..., collections_searched: _Optional[_Iterable[str]] = ..., hits_json: _Optional[str] = ..., envelope_json: _Optional[str] = ..., completion_json: _Optional[str] = ..., created_at: _Optional[str] = ..., skipped_json: _Optional[str] = ...) -> None: ...

class GetSessionResponse(_message.Message):
    __slots__ = ("session_id", "uid", "runbook_ref", "access_level", "compartments", "state", "created_at", "turns")
    SESSION_ID_FIELD_NUMBER: _ClassVar[int]
    UID_FIELD_NUMBER: _ClassVar[int]
    RUNBOOK_REF_FIELD_NUMBER: _ClassVar[int]
    ACCESS_LEVEL_FIELD_NUMBER: _ClassVar[int]
    COMPARTMENTS_FIELD_NUMBER: _ClassVar[int]
    STATE_FIELD_NUMBER: _ClassVar[int]
    CREATED_AT_FIELD_NUMBER: _ClassVar[int]
    TURNS_FIELD_NUMBER: _ClassVar[int]
    session_id: str
    uid: str
    runbook_ref: str
    access_level: int
    compartments: _containers.RepeatedScalarFieldContainer[str]
    state: str
    created_at: str
    turns: _containers.RepeatedCompositeFieldContainer[SessionTurn]
    def __init__(self, session_id: _Optional[str] = ..., uid: _Optional[str] = ..., runbook_ref: _Optional[str] = ..., access_level: _Optional[int] = ..., compartments: _Optional[_Iterable[str]] = ..., state: _Optional[str] = ..., created_at: _Optional[str] = ..., turns: _Optional[_Iterable[_Union[SessionTurn, _Mapping]]] = ...) -> None: ...

class CloseSessionRequest(_message.Message):
    __slots__ = ("session_id",)
    SESSION_ID_FIELD_NUMBER: _ClassVar[int]
    session_id: str
    def __init__(self, session_id: _Optional[str] = ...) -> None: ...
