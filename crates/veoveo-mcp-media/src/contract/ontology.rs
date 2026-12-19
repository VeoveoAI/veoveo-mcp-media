//! Vocabulary asserted by Media's model and prediction owners.
use veoveo_hub_sdk::ontology::VocabularyIri;

pub fn media_model_type() -> VocabularyIri {
    VocabularyIri::new("https://veoveo.ai/vocab/MediaModel").expect("MediaModel IRI")
}
pub fn media_model_types() -> Vec<VocabularyIri> {
    vec![
        VocabularyIri::new("http://www.w3.org/ns/prov#Entity").expect("PROV Entity IRI"),
        media_model_type(),
    ]
}
pub fn media_prediction_type() -> VocabularyIri {
    VocabularyIri::new("https://veoveo.ai/vocab/MediaPrediction").expect("MediaPrediction IRI")
}
pub fn media_prediction_types() -> Vec<VocabularyIri> {
    vec![
        VocabularyIri::new("http://www.w3.org/ns/prov#Activity").expect("PROV Activity IRI"),
        media_prediction_type(),
    ]
}
pub fn model_used_predicate() -> VocabularyIri {
    VocabularyIri::new("http://www.w3.org/ns/prov#used").expect("PROV used IRI")
}
pub fn output_generated_predicate() -> VocabularyIri {
    VocabularyIri::new("http://www.w3.org/ns/prov#generated").expect("PROV generated IRI")
}
