use super::*;

#[test]
fn sanitization_and_path_validation_reject_traversal() {
    assert_eq!(sanitize_export_name("../../foo\\bar\n", "asset"), "foo_bar");
    assert_eq!(sanitize_export_name("CON", "asset"), "_CON");
    assert!(validate_relative_path(Path::new("safe.png")).is_ok());
    assert!(validate_relative_path(Path::new("../escape.png")).is_err());
    assert!(validate_relative_path(Path::new("nested/escape.png")).is_err());
    assert!(validate_relative_path(Path::new("/absolute.png")).is_err());
}
