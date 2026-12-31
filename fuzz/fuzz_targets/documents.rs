//! XML bodies. What was accepted and written again must be accepted again,
//! because settings are shown to clients that send them back.
#![no_main]

use libfuzzer_sys::fuzz_target;
use noglobe_s3::{cors, forwarding, public_access, settings, tagging, xml};

fuzz_target!(|body: &[u8]| {
    let _ = xml::complete_multipart(body);
    let _ = xml::delete_objects(body);
    let _ = xml::create_bucket(body);
    let _ = settings::versioning(body);
    let _ = settings::retention(body);
    let _ = settings::legal_hold(body);
    let _ = settings::encryption(body);
    if let Ok(v) = tagging::from_xml(body, 50) {
        assert_eq!(
            tagging::from_xml(tagging::to_xml(&v).as_bytes(), 50).unwrap(),
            v
        );
        if v.len() <= 10 {
            assert_eq!(tagging::from_query(&tagging::to_query(&v)).unwrap(), v);
        }
    }
    if let Ok(v) = settings::object_lock(body) {
        settings::object_lock(settings::write_object_lock(&v).as_bytes()).unwrap();
    }
    if let Ok(v) = settings::lifecycle(body) {
        settings::lifecycle(settings::write_lifecycle(&v).as_bytes()).unwrap();
    }
    if let Ok(v) = cors::from_xml(body) {
        cors::from_xml(cors::to_xml(&v).as_bytes()).unwrap();
    }
    if let Ok(v) = public_access::from_xml(body) {
        public_access::from_xml(public_access::to_xml(v).as_bytes()).unwrap();
    }
    if let Ok(v) = forwarding::notifications(body) {
        forwarding::notifications(forwarding::write_notifications(&v).as_bytes()).unwrap();
    }
    if let Ok(v) = forwarding::replication(body) {
        forwarding::replication(forwarding::write_replication(&v).as_bytes()).unwrap();
    }
});
