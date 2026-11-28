#[test]
fn checked_percent_rejects_invalid_ingress() {
    use vu1ctl::serial::needle::Percent;
    assert_eq!(Percent::try_make(100).unwrap().raw(), 100);
    assert!(Percent::try_make(101).is_err());
    assert!(serde_json::from_str::<Percent>("101").is_err());
    let p: Percent = serde_json::from_str("50").unwrap();
    assert_eq!(serde_json::to_string(&p).unwrap(), "50");
}
