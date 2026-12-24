use super::*;

#[test]
fn release_selection() {
    let feed = "<entry><id>repo/v4.1.2</id></entry><entry><id>repo/v4.1.10</id></entry><entry><id>repo/bad</id></entry>";
    assert_eq!(latest(feed).unwrap(), "v4.1.10");
    assert!(version("v0.1.1") < version("0.1.2"));
    assert!(latest("<feed/>").is_err());
}
