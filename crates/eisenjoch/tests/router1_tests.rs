mod common;

use eisenjoch::chipdb::BelId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::netlist::PortType;
use eisenjoch::router::router1::Router1Cfg;
use eisenjoch::router::{Congested, Router, Router1, RouterError};
use rstest::rstest;

#[test]
fn default_config() {
    let cfg = Router1Cfg::default();
    assert_eq!(cfg.max_iterations, 500);
    assert_eq!(cfg.rip_up_penalty, 10);
    assert!((cfg.congestion_weight - 1.0).abs() < f64::EPSILON);
    assert_eq!(cfg.bb_margin, 3);
    assert!(!cfg.verbose);
}

#[test]
fn router_error_no_path() {
    let err = RouterError::NoPath("my_net".to_string());
    let msg = format!("{}", err);
    assert!(msg.contains("my_net"));
    assert!(msg.contains("no path"));
}

#[rstest]
#[case::router1(Congested::Nets(5), "5 nets still congested")]
#[case::nroute(Congested::OverusedNodes(5), "5 routing nodes still overused")]
#[case::raster(Congested::Tiles(5), "5 tiles still congested")]
fn router_error_congestion_names_its_unit(#[case] congested: Congested, #[case] text: &str) {
    assert_eq!(
        RouterError::Congestion(100, congested).to_string(),
        format!("Routing failed after 100 iterations, {text}")
    );
}

#[test]
fn router_error_generic() {
    let err = RouterError::Generic("oops".to_string());
    assert!(format!("{}", err).contains("oops"));
}

#[test]
fn route_empty_design() {
    let mut ctx = common::make_context();
    let cfg = Router1Cfg::default();
    let result = Router1.route(&mut ctx, &cfg);
    assert!(result.is_ok());
}

#[test]
fn route_design_with_no_routable_nets() {
    let mut ctx = common::make_context();
    let net_name = ctx.id("no_driver");
    ctx.design.add_net(net_name);

    let cfg = Router1Cfg::default();
    let result = Router1.route(&mut ctx, &cfg);
    assert!(result.is_ok());
}

#[test]
fn route_design_with_no_users() {
    let mut ctx = common::make_context();
    let lut_type = ctx.id("LUT6");
    let port = ctx.id("I0");

    let cell_name = ctx.id("driver");
    let cell_idx = ctx.design.add_cell(cell_name, lut_type);
    ctx.design.cell_edit(cell_idx).add_port(port, PortType::Out);
    ctx.bind_bel(BelId::new(0, 0), cell_idx, PlaceStrength::Placer);

    let net_name = ctx.id("driveronly");
    let net_idx = ctx.design.add_net(net_name);
    ctx.design.net_edit(net_idx).set_driver(cell_idx, port);

    let cfg = Router1Cfg::default();
    let result = Router1.route(&mut ctx, &cfg);
    assert!(result.is_ok());
}

#[test]
fn route_via_trait() {
    let mut ctx = common::make_context();
    let cfg = Router1Cfg::default();
    Router1
        .route(&mut ctx, &cfg)
        .expect("trait dispatch should work");
}
