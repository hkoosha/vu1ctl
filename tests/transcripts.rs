mod serial_support;
use std::thread;
use std::time::{
    Duration,
    Instant,
};

use serial_support::*;
use vu1ctl::serial::backlight::{
    Channel,
    IdentifyColor,
    Rgb,
};
use vu1ctl::serial::controller::{
    DrainLimit,
    MaxFailures,
    QueueCapacity,
    ReplyPayloadLimit,
    RetainedResults,
    RevisionReason,
    drain_limit,
    max_failures,
    queue_capacity,
    reply_payload_limit,
    retained_results,
};
use vu1ctl::serial::easing::{
    Behavior,
    EasingStep,
    EasingTarget,
};
use vu1ctl::serial::image::PreparedImage;
use vu1ctl::serial::needle::{
    CalibrationValue,
    RawDialValue,
};
use vu1ctl::serial::{
    Command,
    CommandResult,
    DeliveryStatus,
    Error,
    HubStatusCode,
    Update,
    hub_status_code,
};
const WAIT: Duration = Duration::from_secs(2);

#[test]
fn startup_is_query_only_and_percent_consumes_its_own_ack() {
    let foreign = frame(
        0x13,
        5,
        &[
            0,
            0,
            0,
            7,
        ],
    );
    let mut response = b"hub debug output\r\n".to_vec();
    response.extend(foreign);
    response.extend(frame(
        3,
        5,
        &[
            0,
            0,
            0,
            0,
        ],
    ));
    let (controller, harness) = Harness::open(
        vec![
            Step::new(b">030400020064\r\n", response),
            Step::ack(b">130300050064003264\r\n"),
        ],
        config(),
    );
    assert_eq!(controller.snapshot()[0].desired_value, None);
    let value = controller
        .admit(uid(), Update::Value(percent(100)), None)
        .unwrap();
    assert_eq!(
        controller.wait(value, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    let color = Rgb {
        red: channel(255),
        blue: channel(128),
        ..Rgb::default()
    };
    let generation = controller
        .admit(uid(), Update::Backlight(color), None)
        .unwrap();
    assert_eq!(
        controller.wait(generation, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(controller.snapshot()[0].confirmed_backlight, Some(color));
    harness.finish(&controller);
}
#[test]
fn all_eight_bit_channels_have_monotonic_single_wire_scaling() {
    let mut steps = Vec::new();
    let mut previous = 0;
    for red in 0u16..=255 {
        let wire = ((red * 100 + 127) / 255) as u8;
        assert!(wire >= previous);
        previous = wire;
        steps.push(Step::ack(request(
            0x13,
            3,
            &[
                0,
                wire,
                0,
                0,
                100,
            ],
        )));
    }
    let (controller, harness) = Harness::open(steps, config());
    for red in 0u16..=255 {
        let color = Rgb {
            red: channel(red as u8),
            ..Rgb::default()
        };
        let generation = controller
            .admit(uid(), Update::Backlight(color), None)
            .unwrap();
        assert_eq!(
            controller.wait(generation, WAIT).unwrap().status,
            DeliveryStatus::Delivered
        );
        assert_eq!(controller.snapshot()[0].confirmed_backlight, Some(color));
    }
    harness.finish(&controller);
}
#[test]
fn generations_survive_away_and_back_during_an_inflight_ack() {
    let (first, release) = Step::ack(b">03040002000A\r\n").gated();
    let (controller, harness) = Harness::open(vec![first], config());
    let original = controller
        .admit(uid(), Update::Value(percent(10)), None)
        .unwrap();
    harness.next_command(3);
    let middle = controller
        .admit(uid(), Update::Value(percent(90)), None)
        .unwrap();
    let latest = controller
        .admit(uid(), Update::Value(percent(10)), None)
        .unwrap();
    assert_eq!(
        controller.delivery(middle).unwrap().status,
        DeliveryStatus::Superseded
    );
    assert_eq!(
        controller.delivery(latest).unwrap().status,
        DeliveryStatus::Accepted
    );
    assert_eq!(controller.snapshot()[0].confirmed_value, None);
    release.send(()).unwrap();
    assert_eq!(
        controller.wait(original, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        controller.wait(latest, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        controller.snapshot()[0].confirmed_value_generation,
        Some(latest)
    );
    harness.finish(&controller);
}
#[test]
fn concurrent_channel_admission_merges_latest_desired_color_atomically() {
    let (first, release) = Step::ack(b">130300050064000064\r\n").gated();
    let (controller, harness) = Harness::open(
        vec![
            first,
            Step::ack(b">130300050064643264\r\n"),
        ],
        config(),
    );
    let red = controller
        .admit(
            uid(),
            Update::Channel {
                channel: Channel::Red,
                value: channel(255),
            },
            None,
        )
        .unwrap();
    harness.next_command(0x13);
    let green = controller
        .admit(
            uid(),
            Update::Channel {
                channel: Channel::Green,
                value: channel(255),
            },
            None,
        )
        .unwrap();
    let blue = controller
        .admit(
            uid(),
            Update::Channel {
                channel: Channel::Blue,
                value: channel(128),
            },
            None,
        )
        .unwrap();
    assert_eq!(
        controller.delivery(green).unwrap().status,
        DeliveryStatus::Superseded
    );
    release.send(()).unwrap();
    assert_eq!(
        controller.wait(red, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        controller.wait(blue, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        controller.snapshot()[0].confirmed_backlight,
        Some(Rgb {
            red: channel(255),
            green: channel(255),
            blue: channel(128),
        })
    );
    harness.finish(&controller);
}
#[test]
fn retry_remains_accepted_until_success_and_failure_exhaustion_rearms_identical_request()
 {
    let (retry, release) = Step::ack(b">030400020037\r\n").gated();
    let steps = vec![
        Step::new(
            b">030400020037\r\n",
            frame(
                3,
                5,
                &[
                    0,
                    0,
                    0,
                    7,
                ],
            ),
        ),
        retry,
        Step::new(
            b">030400020050\r\n",
            frame(
                3,
                5,
                &[
                    0,
                    0,
                    0,
                    7,
                ],
            ),
        ),
        Step::new(
            b">030400020050\r\n",
            frame(
                3,
                5,
                &[
                    0,
                    0,
                    0,
                    7,
                ],
            ),
        ),
        Step::ack(b">030400020050\r\n"),
    ];
    let mut settings = config();
    settings.max_failures = max_failures!(2);
    let (controller, harness) = Harness::open(steps, settings);
    let retrying = controller
        .admit(uid(), Update::Value(percent(55)), None)
        .unwrap();
    harness.next_command(3);
    harness.next_command(3);
    let snapshot = controller.snapshot().remove(0);
    assert_eq!(snapshot.value_failures.raw(), 1);
    assert_eq!(
        snapshot.value_delivery.unwrap().status,
        DeliveryStatus::Accepted
    );
    assert_eq!(
        snapshot.value_last_error,
        Some(Error::HubStatus(hub_status_code!(7)))
    );
    release.send(()).unwrap();
    assert_eq!(
        controller.wait(retrying, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    let failed = controller
        .admit(uid(), Update::Value(percent(80)), None)
        .unwrap();
    assert_eq!(
        controller.wait(failed, WAIT).unwrap().status,
        DeliveryStatus::Failed
    );
    assert!(controller.snapshot()[0].value_pending);
    assert!(controller.snapshot()[0].value_unresponsive);
    let rearmed = controller
        .admit(uid(), Update::Value(percent(80)), None)
        .unwrap();
    assert_ne!(failed, rearmed);
    assert_eq!(
        controller.wait(rearmed, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        controller.delivery(failed).unwrap().status,
        DeliveryStatus::Failed
    );
    assert!(!controller.snapshot()[0].value_unresponsive);
    harness.finish(&controller);
}
#[test]
fn numeric_unknown_status_and_malformed_frames_never_become_success() {
    for response in [
        frame(
            3,
            5,
            &[
                0xde,
                0xad,
                0xbe,
                0xef,
            ],
        ),
        b"<030500030000\r\n".to_vec(),
        b"<03050004000000GG\r\n".to_vec(),
        b"<030600000000\r\n".to_vec(),
        b"<0305\r\n".to_vec(),
    ] {
        let mut settings = config();
        settings.max_failures = max_failures!(1);
        let (controller, harness) = Harness::open(
            vec![Step::new(b">030400020001\r\n", response.clone())],
            settings,
        );
        let generation = controller
            .admit(uid(), Update::Value(percent(1)), None)
            .unwrap();
        let delivery = controller.wait(generation, WAIT).unwrap();
        assert_eq!(delivery.status, DeliveryStatus::Failed);
        if response
            == frame(
                3,
                5,
                &[
                    0xde,
                    0xad,
                    0xbe,
                    0xef,
                ],
            )
        {
            assert_eq!(
                delivery.error,
                Some(Error::HubStatus(hub_status_code!(0xdeadbeef)))
            );
        }
        else {
            assert!(matches!(delivery.error, Some(Error::MalformedReply(_))));
        }
        assert_eq!(controller.snapshot()[0].confirmed_value, None);
        harness.finish(&controller);
    }
}
#[test]
fn timeout_partial_line_and_resynchronization_are_bounded() {
    let mut settings = config();
    settings.max_failures = max_failures!(1);
    settings.reply_timeout = Duration::from_millis(20);
    let (controller, harness) = Harness::open(
        vec![
            Step::new(b">030400020001\r\n", b"<03050004"),
            Step::ack(b">030400020001\r\n"),
        ],
        settings,
    );
    let failed = controller
        .admit(uid(), Update::Value(percent(1)), None)
        .unwrap();
    assert_eq!(
        controller.wait(failed, WAIT).unwrap().error,
        Some(Error::DeadlineExceeded)
    );
    let recovered = controller
        .admit(uid(), Update::Value(percent(1)), None)
        .unwrap();
    assert_eq!(
        controller.wait(recovered, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    harness.finish(&controller);
    let mut settings = config();
    settings.max_failures = max_failures!(1);
    settings.max_reply_bytes = reply_payload_limit!(100);
    settings.max_drain_bytes = drain_limit!(256);
    let (controller, harness) = Harness::open(
        vec![Step::new(b">030400020001\r\n", vec![b'X'; 400])],
        settings,
    );
    let generation = controller
        .admit(uid(), Update::Value(percent(1)), None)
        .unwrap();
    assert!(matches!(
        controller.wait(generation, WAIT).unwrap().error,
        Some(Error::MalformedReply(_))
    ));
    harness.finish(&controller);
}
#[test]
fn raw_calibration_easing_and_diagnostic_bytes_are_big_endian() {
    let easing = easing_bytes([
        0x01020304,
        0x05060708,
        0x090a0b0c,
        0x0d0e0f10,
    ]);
    let steps = vec![
        Step::ack(b">0104000300ABCD\r\n"),
        Step::ack(b">050400050012345678\r\n"),
        Step::ack(b">0604000500FFFFFFFF\r\n"),
        Step::new(b">1802000100\r\n", frame(0x18, 2, &easing)),
        Step::new(b">1102000100\r\n", frame(0x11, 2, &1100u32.to_be_bytes())),
        Step::new(
            b">F3010000\r\n",
            frame(
                0xf3,
                3,
                &[
                    0x0a,
                    0x0b,
                ],
            ),
        ),
    ];
    let (controller, harness) = Harness::open(steps, config());
    controller
        .execute(
            Command::Raw {
                uid: uid(),
                value: RawDialValue::try_make(0xabcd).unwrap(),
            },
            WAIT,
        )
        .unwrap();
    controller
        .execute(
            Command::Calibrate {
                uid: uid(),
                value: CalibrationValue::try_make(0x12345678).unwrap(),
                half: false,
            },
            WAIT,
        )
        .unwrap();
    controller
        .execute(
            Command::Calibrate {
                uid: uid(),
                value: CalibrationValue::try_make(u32::MAX).unwrap(),
                half: true,
            },
            WAIT,
        )
        .unwrap();
    match controller
        .execute(Command::EasingGet { uid: uid() }, WAIT)
        .unwrap()
    {
        CommandResult::Easing(value) => {
            assert_eq!(value.needle_step.raw(), 0x01020304);
            assert_eq!(value.needle_period, Duration::from_millis(0x05060708));
            assert_eq!(value.backlight_step.raw(), 0x090a0b0c);
            assert_eq!(
                value.backlight_period,
                Duration::from_millis(0x0d0e0f10)
            );
        }
        other => panic!("unexpected result {other:?}"),
    }
    assert!(matches!(
        controller
            .execute(Command::RxBuffer { uid: uid() }, WAIT)
            .unwrap(),
        CommandResult::Number(bytes) if bytes.raw() == 1100
    ));
    assert!(
        matches!(controller.execute(Command::I2cScan,WAIT).unwrap(),CommandResult::Bytes(bytes) if bytes==[0x0a,0x0b])
    );
    harness.finish(&controller);
}
#[test]
fn easing_composite_reports_partial_ack_without_retrying_configuration() {
    let (controller, harness) = Harness::open(
        vec![
            Step::ack(b">140200050000000014\r\n"),
            Step::new(
                b">150200050000000032\r\n",
                frame(
                    0x15,
                    5,
                    &[
                        0,
                        0,
                        0,
                        7,
                    ],
                ),
            ),
        ],
        config(),
    );
    let error = controller
        .execute(
            Command::EasingSet {
                uid: uid(),
                target: EasingTarget::Needle,
                step: Some(EasingStep::try_make(20).unwrap()),
                period: Some(Duration::from_millis(50)),
            },
            WAIT,
        )
        .unwrap_err();
    assert!(
        matches!(error,Error::Stage { stage,completed,source } if stage=="needle_period" && completed==["needle_step"] && *source==Error::HubStatus(hub_status_code!(7)))
    );
    harness.finish(&controller);
}
#[test]
fn every_behavior_and_identification_preset_has_real_wire_effects() {
    for (preset, needle, backlight) in [
        (Behavior::Responsive, 20, 20),
        (Behavior::Balanced, 5, 10),
        (Behavior::Smooth, 1, 5),
    ] {
        let steps = vec![
            Step::ack(request(
                0x14,
                2,
                &[
                    0,
                    0,
                    0,
                    0,
                    needle,
                ],
            )),
            Step::ack(request(
                0x15,
                2,
                &[
                    0,
                    0,
                    0,
                    0,
                    50,
                ],
            )),
            Step::ack(request(
                0x16,
                2,
                &[
                    0,
                    0,
                    0,
                    0,
                    backlight,
                ],
            )),
            Step::ack(request(
                0x17,
                2,
                &[
                    0,
                    0,
                    0,
                    0,
                    50,
                ],
            )),
            Step::new(
                b">1802000100\r\n",
                frame(
                    0x18,
                    2,
                    &easing_bytes([
                        u32::from(needle),
                        50,
                        u32::from(backlight),
                        50,
                    ]),
                ),
            ),
        ];
        let (controller, harness) = Harness::open(steps, config());
        assert!(
            matches!(controller.execute(Command::Behavior { uid:uid(),preset },WAIT).unwrap(),CommandResult::Easing(value) if value==preset.config())
        );
        harness.finish(&controller);
    }
    // The fifth byte is the unlit white channel, always sent at its maximum.
    for (color, payload, value) in [
        (
            IdentifyColor::Red,
            [
                0,
                100,
                0,
                0,
                100,
            ],
            50,
        ),
        (
            IdentifyColor::Green,
            [
                0,
                0,
                100,
                0,
                100,
            ],
            50,
        ),
        (
            IdentifyColor::Blue,
            [
                0,
                0,
                0,
                100,
                100,
            ],
            50,
        ),
        (
            IdentifyColor::Off,
            [
                0,
                0,
                0,
                0,
                100,
            ],
            0,
        ),
    ] {
        let (controller, harness) = Harness::open(
            vec![
                Step::ack(request(0x13, 3, &payload)),
                Step::ack(request(
                    3,
                    4,
                    &[
                        0,
                        value,
                    ],
                )),
            ],
            config(),
        );
        controller
            .execute(Command::Identify { uid: uid(), color }, WAIT)
            .unwrap();
        let snapshot = controller.snapshot().remove(0);
        assert_eq!(snapshot.confirmed_value, Some(percent(value)));
        assert_eq!(snapshot.confirmed_backlight, Some(Rgb::identify(color)));
        harness.finish(&controller);
    }
}
fn reload_steps(
    protocol: &[u8],
    easing: [u32; 4],
) -> Vec<Step> {
    vec![
        Step::new(b">0B02000100\r\n", frame(11, 2, uid().bytes())),
        Step::new(b">1902000100\r\n", frame(0x19, 2, b"hash")),
        Step::new(b">2002000100\r\n", frame(0x20, 2, b"fw")),
        Step::new(b">2102000100\r\n", frame(0x21, 2, b"hw")),
        Step::new(b">2202000100\r\n", frame(0x22, 2, protocol)),
        Step::new(b">1802000100\r\n", frame(0x18, 2, &easing_bytes(easing))),
    ]
}
#[test]
fn reload_publishes_only_successful_metadata_fields_and_checks_identity() {
    let steps = vec![
        Step::new(b">0B02000100\r\n", frame(11, 2, uid().bytes())),
        Step::new(b">1902000100\r\n", frame(0x19, 2, b"hash")),
        Step::new(
            b">2002000100\r\n",
            frame(
                0x20,
                5,
                &[
                    0,
                    0,
                    0,
                    7,
                ],
            ),
        ),
    ];
    let (controller, harness) = Harness::open(steps, config());
    let error = controller
        .execute(Command::Reload { uid: uid() }, WAIT)
        .unwrap_err();
    assert!(
        matches!(error,Error::Stage { stage,completed,.. } if stage=="firmware" && completed==["identity","build"])
    );
    let snapshot = controller.snapshot().remove(0);
    assert_eq!(snapshot.metadata_fields.build.as_deref(), Some("hash"));
    assert_eq!(snapshot.metadata_fields.firmware, None);
    assert_eq!(snapshot.metadata, None);
    harness.finish(&controller);
    let (controller, harness) = Harness::open(
        vec![Step::new(b">0B02000100\r\n", frame(11, 2, &[9; 12]))],
        config(),
    );
    let revision = controller.revision(uid()).unwrap();
    assert!(
        matches!(controller.execute(Command::Reload { uid:uid() },WAIT),Err(Error::Stage { stage,.. }) if stage=="identity")
    );
    assert!(controller.snapshot().is_empty());
    assert_eq!(
        controller.revision_reason(uid(), revision).unwrap(),
        Some(RevisionReason::Refreshed)
    );
    harness.finish(&controller);
}
#[test]
fn unchanged_refresh_preserves_revision_but_changed_control_is_invalidating() {
    let mut steps = reload_steps(
        b"v1",
        [
            5,
            50,
            10,
            50,
        ],
    );
    steps.extend(reload_steps(
        b"v1",
        [
            5,
            50,
            10,
            50,
        ],
    ));
    steps.extend(reload_steps(
        b"v2",
        [
            5,
            50,
            10,
            50,
        ],
    ));
    steps.push(Step::new(
        b">1802000100\r\n",
        frame(
            0x18,
            2,
            &easing_bytes([
                20,
                50,
                10,
                50,
            ]),
        ),
    ));
    let (controller, harness) = Harness::open(steps, config());
    let initial = controller.revision(uid()).unwrap();
    controller
        .execute(Command::Reload { uid: uid() }, WAIT)
        .unwrap();
    assert_eq!(controller.revision(uid()).unwrap(), initial);
    controller
        .execute(Command::Reload { uid: uid() }, WAIT)
        .unwrap();
    assert_eq!(controller.revision_reason(uid(), initial).unwrap(), None);
    controller
        .execute(Command::Reload { uid: uid() }, WAIT)
        .unwrap();
    assert_eq!(
        controller.revision_reason(uid(), initial).unwrap(),
        Some(RevisionReason::Refreshed)
    );
    let revision = controller.revision(uid()).unwrap();
    controller
        .execute(Command::EasingGet { uid: uid() }, WAIT)
        .unwrap();
    assert_eq!(
        controller.revision_reason(uid(), revision).unwrap(),
        Some(RevisionReason::ConfigChanged)
    );
    assert!(matches!(
        controller.admit(uid(), Update::Value(percent(1)), Some(revision)),
        Err(Error::DeliveryFailure(_))
    ));
    harness.finish(&controller);
}
#[test]
fn rescans_publish_empty_maps_and_rebind_continuously_online_uid_without_revision_change()
 {
    let steps = vec![
        Step::ack(b">0C010000\r\n"),
        Step::new(
            b">07010000\r\n",
            frame(
                7,
                2,
                &[
                    0,
                    1,
                ],
            ),
        ),
        Step::new(b">0B02000101\r\n", frame(11, 2, uid().bytes())),
        Step::ack(b">03040002012A\r\n"),
        Step::ack(b">0C010000\r\n"),
        Step::new(b">07010000\r\n", frame(7, 2, &[])),
    ];
    let (controller, harness) = Harness::open(steps, config());
    let revision = controller.revision(uid()).unwrap();
    controller.execute(Command::Scan, WAIT).unwrap();
    assert_eq!(controller.revision(uid()).unwrap(), revision);
    assert_eq!(controller.snapshot()[0].index.raw(), 1);
    let generation = controller
        .admit(uid(), Update::Value(percent(42)), Some(revision))
        .unwrap();
    assert_eq!(
        controller.wait(generation, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    controller.execute(Command::Scan, WAIT).unwrap();
    assert!(controller.snapshot().is_empty());
    assert!(matches!(
        controller.revision(uid()),
        Err(Error::OfflineDevice(_))
    ));
    assert_eq!(
        controller.revision_reason(uid(), revision).unwrap(),
        Some(RevisionReason::DialDisappeared)
    );
    harness.finish(&controller);
}
#[test]
fn failed_reset_preserves_pending_stream_generation_and_success_rearms_latest_desired()
 {
    let mut settings = config();
    settings.update_interval = Duration::from_secs(1);
    let (controller, harness) = Harness::open(
        vec![
            Step::new(
                b">09010000\r\n",
                frame(
                    9,
                    5,
                    &[
                        0,
                        0,
                        0,
                        7,
                    ],
                ),
            ),
        ],
        settings,
    );
    let revision = controller.revision(uid()).unwrap();
    let generation = controller
        .admit(uid(), Update::Value(percent(90)), Some(revision))
        .unwrap();
    assert_eq!(
        controller.execute(Command::Reset, WAIT).unwrap_err(),
        Error::HubStatus(hub_status_code!(7))
    );
    let snapshot = controller.snapshot().remove(0);
    assert_eq!(snapshot.revision, revision);
    assert_eq!(snapshot.desired_value, Some(percent(90)));
    assert_eq!(snapshot.value_delivery.unwrap().generation, generation);
    assert!(snapshot.value_pending);
    harness.finish(&controller);
    let (reset, release_reset) = Step::ack(b">09010000\r\n").gated();
    let (value, release_value) = Step::ack(b">03040002005A\r\n").gated();
    let (controller, harness) = Harness::open(
        vec![
            Step::ack(b">03040002000A\r\n"),
            reset,
            value,
        ],
        config(),
    );
    let original = controller
        .admit(uid(), Update::Value(percent(10)), None)
        .unwrap();
    controller.wait(original, WAIT).unwrap();
    let revision = controller.revision(uid()).unwrap();
    let resetting = controller.clone();
    let reset_thread =
        thread::spawn(move || resetting.execute(Command::Reset, WAIT));
    harness.next_command(9);
    let pending = controller
        .admit(uid(), Update::Value(percent(90)), Some(revision))
        .unwrap();
    release_reset.send(()).unwrap();
    reset_thread.join().unwrap().unwrap();
    harness.next_command(3);
    let snapshot = controller.snapshot().remove(0);
    assert_eq!(snapshot.desired_value, Some(percent(90)));
    assert_eq!(snapshot.confirmed_value, None);
    assert_eq!(
        controller.delivery(pending).unwrap().status,
        DeliveryStatus::Superseded
    );
    let rearmed = snapshot.value_delivery.unwrap().generation;
    release_value.send(()).unwrap();
    assert_eq!(
        controller.wait(rearmed, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    harness.finish(&controller);
}
#[test]
fn software_reapply_preserves_latest_revision_bound_desired_state() {
    let mut settings = config();
    settings.update_interval = Duration::from_millis(20);
    let (controller, harness) =
        Harness::open(vec![Step::ack(b">03040002005A\r\n")], settings);
    let revision = controller.revision(uid()).unwrap();
    let old = controller
        .admit(uid(), Update::Value(percent(90)), Some(revision))
        .unwrap();
    let snapshot = match controller
        .execute(Command::Reapply { uid: uid() }, WAIT)
        .unwrap()
    {
        CommandResult::Dial(snapshot) => snapshot,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(snapshot.desired_value, Some(percent(90)));
    let generation = snapshot.value_delivery.unwrap().generation;
    assert_ne!(generation, old);
    assert_eq!(
        controller.wait(generation, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    harness.finish(&controller);
}
#[test]
fn a_steady_stream_is_written_within_one_update_interval() {
    let mut settings = config();
    settings.update_interval = Duration::from_millis(300);
    let (controller, harness) =
        Harness::open(vec![Step::ack(b">03040002000A\r\n")], settings);
    let started = Instant::now();
    let mut confirmed_during_stream = false;
    while started.elapsed() < Duration::from_secs(1) {
        controller
            .admit(uid(), Update::Value(percent(10)), None)
            .unwrap();
        confirmed_during_stream |=
            controller.snapshot().remove(0).confirmed_value
                == Some(percent(10));
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        confirmed_during_stream,
        "admissions closer than the interval must not postpone the write forever"
    );
    harness.finish(&controller);
}
/// Each provisioning round: provision, rescan, then the device map it reports.
fn provision_round(map: &[u8]) -> [Step; 3] {
    [
        Step::ack(b">08010000\r\n"),
        Step::ack(b">0C010000\r\n"),
        Step::new(b">07010000\r\n", frame(7, 2, map)),
    ]
}
#[test]
fn provisioning_and_power_have_ack_barriers_and_truthful_health() {
    let mut steps: Vec<_> =
        (0..3).flat_map(|_| provision_round(&[1])).collect();
    steps.extend([
        Step::new(b">0B02000100\r\n", frame(11, 2, uid().bytes())),
        Step::ack(b">0A02000100\r\n"),
        Step::ack(b">0A02000101\r\n"),
        Step::ack(b">03040002002A\r\n"),
    ]);
    let (controller, harness) = Harness::open(steps, config());
    let revision = controller.revision(uid()).unwrap();
    controller.execute(Command::Provision, WAIT).unwrap();
    assert_eq!(
        controller.revision_reason(uid(), revision).unwrap(),
        Some(RevisionReason::Provisioned)
    );
    controller
        .execute(Command::Power { on: false }, WAIT)
        .unwrap();
    assert!(!controller.health().powered);
    let accepted = controller
        .admit(uid(), Update::Value(percent(42)), None)
        .unwrap();
    assert_eq!(controller.health().pending_values, 1);
    controller
        .execute(Command::Power { on: true }, WAIT)
        .unwrap();
    let generation = controller.snapshot()[0]
        .value_delivery
        .as_ref()
        .unwrap()
        .generation;
    assert_eq!(
        controller.delivery(accepted).unwrap().status,
        DeliveryStatus::Superseded
    );
    assert_eq!(
        controller.wait(generation, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    assert!(controller.health().powered);
    harness.finish(&controller);
}
#[test]
fn provisioning_repeats_rounds_until_two_bring_no_new_dial() {
    // The online count grows for two rounds, then holds for two.
    let mut steps: Vec<_> = (1..=5)
        .flat_map(|round: usize| provision_round(&vec![1; round.min(3)]))
        .collect();
    let second = vu1ctl::serial::device::DialUid::from_bytes([0xaa; 12]);
    let third = vu1ctl::serial::device::DialUid::from_bytes([0xbb; 12]);
    steps.extend([
        Step::new(b">0B02000100\r\n", frame(11, 2, uid().bytes())),
        Step::new(b">0B02000101\r\n", frame(11, 2, second.bytes())),
        Step::new(b">0B02000102\r\n", frame(11, 2, third.bytes())),
    ]);
    let (controller, harness) = Harness::open(steps, config());
    controller.execute(Command::Provision, WAIT).unwrap();
    let online: Vec<_> = controller
        .snapshot()
        .iter()
        .map(|dial| (dial.uid, dial.index.raw()))
        .collect();
    assert_eq!(
        online,
        [
            (uid(), 0),
            (second, 1),
            (third, 2)
        ]
    );
    harness.finish(&controller);
}
#[test]
fn bounded_control_queue_does_not_block_admission_snapshots_or_starve_updates()
{
    let (first, release) = Step::new(
        b">1802000100\r\n",
        frame(
            0x18,
            2,
            &easing_bytes([
                5,
                50,
                10,
                50,
            ]),
        ),
    )
    .gated();
    let mut settings = config();
    settings.capacity = queue_capacity!(1);
    let (controller, harness) = Harness::open(
        vec![
            first,
            Step::ack(b">030400020042\r\n"),
            Step::new(
                b">1802000100\r\n",
                frame(
                    0x18,
                    2,
                    &easing_bytes([
                        5,
                        50,
                        10,
                        50,
                    ]),
                ),
            ),
        ],
        settings,
    );
    let first = controller.clone();
    let first_thread = thread::spawn(move || {
        first.execute(Command::EasingGet { uid: uid() }, WAIT)
    });
    harness.next_command(0x18);
    let second = controller.clone();
    let second_thread = thread::spawn(move || {
        second.execute(Command::EasingGet { uid: uid() }, WAIT)
    });
    let deadline = Instant::now() + WAIT;
    while controller.health().queued_commands == 0 {
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(
        controller
            .execute(Command::EasingGet { uid: uid() }, WAIT)
            .unwrap_err(),
        Error::Overloaded
    );
    let generation = controller
        .admit(uid(), Update::Value(percent(66)), None)
        .unwrap();
    assert_eq!(controller.snapshot()[0].desired_value, Some(percent(66)));
    assert_eq!(controller.health().pending_values, 1);
    release.send(()).unwrap();
    first_thread.join().unwrap().unwrap();
    second_thread.join().unwrap().unwrap();
    assert_eq!(
        controller.wait(generation, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    harness.finish(&controller);
}
fn image_steps(
    bytes: &[u8],
    fail: Option<&str>,
) -> Vec<Step> {
    let mut steps = Vec::new();
    for (name, command, payload) in [
        (
            "clear",
            0x0d,
            vec![
                0,
                0,
            ],
        ),
        (
            "origin",
            0x0e,
            vec![
                0,
                0,
                0,
                0,
                0,
            ],
        ),
    ] {
        let request = request(command, 2, &payload);
        if fail == Some(name) {
            steps.push(Step::new(
                request,
                frame(
                    command,
                    5,
                    &[
                        0,
                        0,
                        0,
                        7,
                    ],
                ),
            ));
            return steps;
        }
        steps.push(Step::ack(request));
    }
    for (number, chunk) in bytes.chunks(1000).enumerate() {
        let mut payload = vec![0];
        payload.extend_from_slice(chunk);
        let request = request(0x0f, 2, &payload);
        if fail == Some(format!("chunk_{}", number + 1).as_str()) {
            steps.push(Step::new(
                request,
                frame(
                    0x0f,
                    5,
                    &[
                        0,
                        0,
                        0,
                        7,
                    ],
                ),
            ));
            return steps;
        }
        steps.push(Step::ack(request));
    }
    let request = b">1002000100\r\n";
    if fail == Some("show") {
        steps.push(Step::new(
            request,
            frame(
                0x10,
                5,
                &[
                    0,
                    0,
                    0,
                    7,
                ],
            ),
        ));
    }
    else {
        steps.push(Step::ack(request));
    }
    steps
}
#[test]
fn image_transfer_preserves_stages_and_never_confirms_a_failed_show_or_chunk() {
    for failed_stage in [
        None,
        Some("clear"),
        Some("origin"),
        Some("chunk_2"),
        Some("show"),
    ] {
        let image = PreparedImage::from_device_bytes(vec![0xff; 3600]).unwrap();
        let mut settings = config();
        settings.max_failures = max_failures!(1);
        let (controller, harness) =
            Harness::open(image_steps(image.bytes(), failed_stage), settings);
        let generation = controller
            .admit(uid(), Update::Image(image.clone()), None)
            .unwrap();
        let delivery = controller.wait(generation, WAIT).unwrap();
        if let Some(expected) = failed_stage {
            assert_eq!(delivery.status, DeliveryStatus::Failed);
            assert!(
                matches!(delivery.error,Some(Error::Stage { stage,source,.. }) if stage==expected && *source==Error::HubStatus(hub_status_code!(7)))
            );
            assert_eq!(
                controller.snapshot()[0].confirmed_image_generation,
                None
            );
            assert!(controller.snapshot()[0].image_pending);
        }
        else {
            assert_eq!(delivery.status, DeliveryStatus::Delivered);
            assert_eq!(
                controller.snapshot()[0].confirmed_image_generation,
                Some(generation)
            );
        }
        assert!(image.bytes().iter().all(|byte| *byte == 0xff));
        harness.finish(&controller);
    }
}
#[test]
fn image_replacement_keeps_inflight_bytes_immutable_and_latest_generation_pending()
 {
    let old = PreparedImage::from_device_bytes(vec![0xff; 3600]).unwrap();
    let new = PreparedImage::from_device_bytes(vec![0; 3600]).unwrap();
    let mut steps = image_steps(old.bytes(), None);
    let (gated, release) = steps.remove(2).gated();
    steps.insert(2, gated);
    steps.extend(image_steps(new.bytes(), None));
    let (controller, harness) = Harness::open(steps, config());
    let original = controller.admit(uid(), Update::Image(old), None).unwrap();
    harness.next_command(0x0f);
    let replacement =
        controller.admit(uid(), Update::Image(new), None).unwrap();
    assert_eq!(
        controller.delivery(replacement).unwrap().status,
        DeliveryStatus::Accepted
    );
    release.send(()).unwrap();
    assert_eq!(
        controller.wait(original, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        controller.wait(replacement, WAIT).unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        controller.snapshot()[0].confirmed_image_generation,
        Some(replacement)
    );
    harness.finish(&controller);
}
#[test]
fn rx_capacity_failure_is_reported_before_any_display_stage() {
    let mut settings = config();
    settings.max_failures = max_failures!(1);
    let (controller, harness) = Harness::open(
        vec![
            Step::new(
                b">1102000100\r\n",
                frame(0x11, 2, &1000u32.to_be_bytes()),
            ),
        ],
        settings,
    );
    controller
        .execute(Command::RxBuffer { uid: uid() }, WAIT)
        .unwrap();
    let generation = controller
        .admit(
            uid(),
            Update::Image(
                PreparedImage::from_device_bytes(vec![0; 3600]).unwrap(),
            ),
            None,
        )
        .unwrap();
    assert!(matches!(
        controller.wait(generation, WAIT).unwrap().error,
        Some(Error::InvalidInput(_))
    ));
    harness.finish(&controller);
}
#[test]
fn shutdown_joins_and_zero_off_only_confirm_successful_acks() {
    let (controller, harness) = Harness::open(
        vec![
            Step::ack(b">030400020000\r\n"),
            Step::ack(b">130300050000000064\r\n"),
        ],
        config(),
    );
    controller.shutdown(true, WAIT).unwrap();
    assert_eq!(controller.snapshot()[0].confirmed_value, Some(percent(0)));
    assert_eq!(
        controller.snapshot()[0].confirmed_backlight,
        Some(Rgb::default())
    );
    assert!(!controller.health().connected);
    harness.finish(&controller);
    let (controller, harness) = Harness::open(
        vec![
            Step::new(
                b">030400020000\r\n",
                frame(
                    3,
                    5,
                    &[
                        0,
                        0,
                        0,
                        7,
                    ],
                ),
            ),
            Step::ack(b">130300050000000064\r\n"),
        ],
        config(),
    );
    assert!(
        matches!(controller.shutdown(true,WAIT),Err(Error::Stage { stage,completed,.. }) if stage.starts_with("zero_") && completed.len()==1)
    );
    assert_eq!(controller.snapshot()[0].confirmed_value, None);
    assert_eq!(
        controller.snapshot()[0].confirmed_backlight,
        Some(Rgb::default())
    );
    assert_eq!(harness.log().len(), 4);
}
#[test]
fn disconnected_hub_invalidates_sessions_without_retrying_disruptive_commands()
{
    let mut step = Step::new(b">050400050000000064\r\n", []);
    step.disconnect = true;
    let (controller, harness) = Harness::open(vec![step], config());
    let revision = controller.revision(uid()).unwrap();
    assert!(matches!(
        controller.execute(
            Command::Calibrate {
                uid: uid(),
                value: CalibrationValue::try_make(100).unwrap(),
                half: false
            },
            WAIT
        ),
        Err(Error::Disconnected(_))
    ));
    assert!(!controller.health().connected);
    assert_eq!(
        controller.revision_reason(uid(), revision).unwrap(),
        Some(RevisionReason::HubDisconnected)
    );
    assert!(matches!(
        controller.admit(uid(), Update::Value(percent(1)), None),
        Err(Error::Disconnected(_))
    ));
    harness.finish(&controller);
}
#[test]
fn retained_results_are_bounded_and_unknown_devices_are_rejected_before_io() {
    let mut settings = config();
    settings.retained_results = retained_results!(1);
    let (controller, harness) = Harness::open(
        vec![
            Step::ack(b">030400020001\r\n"),
            Step::ack(b">030400020002\r\n"),
            Step::ack(b">030400020003\r\n"),
        ],
        settings,
    );
    let mut generations = Vec::new();
    for value in 1..=3 {
        let generation = controller
            .admit(uid(), Update::Value(percent(value)), None)
            .unwrap();
        controller.wait(generation, WAIT).unwrap();
        generations.push(generation);
    }
    assert!(matches!(
        controller.delivery(generations[0]),
        Err(Error::InvalidInput(_))
    ));
    assert_eq!(
        controller.delivery(generations[2]).unwrap().status,
        DeliveryStatus::Delivered
    );
    let unknown = vu1ctl::serial::device::DialUid::from_bytes([0xaa; 12]);
    assert!(matches!(
        controller.admit(unknown, Update::Value(percent(1)), None),
        Err(Error::UnknownDevice(_))
    ));
    assert!(matches!(
        controller.execute(
            Command::Raw {
                uid: unknown,
                value: RawDialValue::try_make(1).unwrap()
            },
            WAIT
        ),
        Err(Error::UnknownDevice(_))
    ));
    harness.finish(&controller);
}
