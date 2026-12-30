// RUN: opt --technology=tests/technologies/ice40 --passes=map-memories,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @old_data(
// CHECK: [[ENABLE:%.+]] = seq.firreg %we clock %clk : i1
// CHECK: [[ADDRESS:%.+]] = seq.firreg %w clock %clk : i8
// CHECK: [[DATA:%.+]] = seq.firreg %d clock %clk : i16
// CHECK: [[MEETS:%.+]] = comb.icmp eq [[ADDRESS]], %r : i8
// CHECK: [[HIT:%.+]] = comb.and {{(bin )?}}[[ENABLE]], [[MEETS]] : i1
// CHECK: [[SHOWS:%.+]] = seq.firreg [[HIT]] clock %clk : i1
// CHECK: [[NEW:%.+]] = seq.firreg [[DATA]] clock %clk : i16
// CHECK: [[LANES:%.+]] = comb.replicate [[ENABLE]] : (i1) -> i16
// CHECK: hw.instance "m.0.0" @"$block_ram"<{{.+}}WD: [[DATA]]: i16, WE: [[LANES]]: i16
// CHECK: comb.mux {{(bin )?}}[[SHOWS]], [[NEW]], {{%.+}} : i16
hw.module @old_data(in %clk : !seq.clock, in %w : i8, in %r : i8, in %d : i16, in %we : i1, out q : i16) {
  %m = seq.firmem 0, 1, old, port_order : <256 x 16>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <256 x 16>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <256 x 16>
  %q = seq.firreg %0 clock %clk : i16
  hw.output %q : i16
}

// CHECK-LABEL: hw.module @new_data(
// CHECK: [[MEETS:%.+]] = comb.icmp eq %w, %r : i8
// CHECK: [[HIT:%.+]] = comb.and {{(bin )?}}%we, [[MEETS]] : i1
// CHECK: [[SHOWS:%.+]] = seq.firreg [[HIT]] clock %clk : i1
// CHECK: [[NEW:%.+]] = seq.firreg %d clock %clk : i16
// CHECK: comb.mux {{(bin )?}}[[SHOWS]], [[NEW]], {{%.+}} : i16
hw.module @new_data(in %clk : !seq.clock, in %w : i8, in %r : i8, in %d : i16, in %we : i1, out q : i16) {
  %a = seq.firreg %r clock %clk : i8
  %m = seq.firmem 0, 1, old, port_order : <256 x 16>
  %0 = seq.firmem.read_port %m[%a], clock %clk : <256 x 16>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <256 x 16>
  hw.output %0 : i16
}

// CHECK-LABEL: hw.module @reset(
// CHECK: [[LOADED:%.+]] = seq.firreg %true clock %e reset sync %s, %false : i1
// CHECK: [[RESET:%.+]] = comb.xor {{(bin )?}}[[LOADED]], %true : i1
// CHECK: comb.mux {{(bin )?}}[[RESET]], %c5_i16, {{%.+}} : i16
hw.module @reset(in %c : !seq.clock, in %e : !seq.clock, in %w : i8, in %r : i8, in %d : i16, in %we : i1, in %s : i1, out q : i16) {
  %c5 = hw.constant 5 : i16
  %m = seq.firmem 0, 1, old, port_order : <256 x 16>
  %0 = seq.firmem.read_port %m[%r], clock %e : <256 x 16>
  seq.firmem.write_port %m[%w] = %d, clock %c enable %we : <256 x 16>
  %q = seq.firreg %0 clock %e reset sync %s, %c5 : i16
  hw.output %q : i16
}
