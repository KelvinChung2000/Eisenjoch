// RUN: opt --technology=../../technologies/xc7 --passes=map-memories,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @read_first(
// CHECK-NOT: seq.firreg
// CHECK: hw.instance "m.0.0" @"$block_ram_simple_dual"<SIZE: i32 = 14, WIDTH: i32 = 36, READ_FIRST: i32 = 1,{{.+}}EN_R: %re: i1
hw.module @read_first(in %clk : !seq.clock, in %w : i9, in %r : i9, in %d : i36, in %we : i1, in %re : i1, out q : i36) {
  %m = seq.firmem 0, 1, old, port_order : <512 x 36>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <512 x 36>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <512 x 36>
  %1 = comb.mux %re, %0, %q : i36
  %q = seq.firreg %1 clock %clk : i36
  hw.output %q : i36
}

// CHECK-LABEL: hw.module @write_first(
// CHECK-NOT: seq.firreg
// CHECK: hw.instance "m.0.0" @"$block_ram"<SIZE: i32 = 14, WIDTH: i32 = 18, WRITE_MODE_A: i32 = 1,{{.+}}WD_A: %d: i18
hw.module @write_first(in %clk : !seq.clock, in %a : i10, in %d : i18, in %we : i1, out q : i18) {
  %m = seq.firmem 0, 1, old, port_order : <1024 x 18>
  %0 = seq.firmem.read_port %m[%a], clock %clk : <1024 x 18>
  seq.firmem.write_port %m[%a] = %d, clock %clk enable %we : <1024 x 18>
  %1 = comb.mux %we, %d, %0 : i18
  %q = seq.firreg %1 clock %clk : i18
  hw.output %q : i18
}

// CHECK-LABEL: hw.module @no_change(
// CHECK-NOT: seq.firreg
// CHECK: hw.instance "m.0.0" @"$block_ram"<{{.+}}WRITE_MODE_A: i32 = 0,{{.+}}EN_A: %true: i1
hw.module @no_change(in %clk : !seq.clock, in %a : i10, in %d : i18, in %we : i1, out q : i18) {
  %m = seq.firmem 0, 1, old, port_order : <1024 x 18>
  %0 = seq.firmem.read_port %m[%a], clock %clk : <1024 x 18>
  seq.firmem.write_port %m[%a] = %d, clock %clk enable %we : <1024 x 18>
  %1 = comb.mux %we, %q, %0 : i18
  %q = seq.firreg %1 clock %clk : i18
  hw.output %q : i18
}

// CHECK-LABEL: hw.module @address_register(
// CHECK-NOT: %a = seq.firreg
// CHECK: [[MEETS:%.+]] = comb.icmp eq %w, %r : i10
// CHECK: [[HIT:%.+]] = comb.and {{(bin )?}}%we, [[MEETS]] : i1
// CHECK: [[SHOWS:%.+]] = seq.firreg [[HIT]] clock %clk : i1
// CHECK: [[NEW:%.+]] = seq.firreg %d clock %clk : i18
// CHECK: comb.mux {{(bin )?}}[[SHOWS]], [[NEW]], {{%.+}} : i18
hw.module @address_register(in %clk : !seq.clock, in %w : i10, in %r : i10, in %d : i18, in %we : i1, out q : i18) {
  %a = seq.firreg %r clock %clk : i10
  %m = seq.firmem 0, 1, old, port_order : <1024 x 18>
  %0 = seq.firmem.read_port %m[%a], clock %clk : <1024 x 18>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <1024 x 18>
  hw.output %0 : i18
}

// CHECK-LABEL: hw.module @two_clocks(
// CHECK: [[WRITE:%.+]] = seq.from_clock %c
// CHECK: [[READ:%.+]] = seq.from_clock %e
// CHECK-NOT: seq.firreg
// CHECK: hw.instance "m.0.0" @"$block_ram"<{{.+}}CLK_A: [[WRITE]]: i1,{{.+}}CLK_B: [[READ]]: i1,
hw.module @two_clocks(in %c : !seq.clock, in %e : !seq.clock, in %w : i10, in %r : i10, in %d : i18, in %we : i1, out q : i18) {
  %m = seq.firmem 0, 1, old, port_order : <1024 x 18>
  %0 = seq.firmem.read_port %m[%r], clock %e : <1024 x 18>
  seq.firmem.write_port %m[%w] = %d, clock %c enable %we : <1024 x 18>
  %q = seq.firreg %0 clock %e : i18
  hw.output %q : i18
}

// CHECK-LABEL: hw.module @reset_and_start(
// CHECK-NOT: seq.firreg
// CHECK: hw.instance "m.0.0" @"$block_ram"<{{.+}}RESET_B: i18 = 5, START_B: i18 = 3>({{.+}}RST_B: %s: i1
hw.module @reset_and_start(in %clk : !seq.clock, in %w : i10, in %r : i10, in %d : i18, in %we : i1, in %s : i1, out q : i18) {
  %c5 = hw.constant 5 : i18
  %m = seq.firmem 0, 1, old, port_order : <1024 x 18>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <1024 x 18>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <1024 x 18>
  %q = seq.firreg %0 clock %clk reset sync %s, %c5 preset 3 : i18
  hw.output %q : i18
}

// CHECK-LABEL: hw.module @register_with_another_use(
// CHECK-NOT: $block_ram
// CHECK: hw.instance "m.0.0" @"$lut_ram_
// CHECK: %q = seq.firreg
hw.module @register_with_another_use(in %clk : !seq.clock, in %w : i10, in %r : i10, in %d : i18, in %we : i1, out q : i18, out p : i18) {
  %m = seq.firmem 0, 1, old, port_order : <1024 x 18>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <1024 x 18>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <1024 x 18>
  %q = seq.firreg %0 clock %clk : i18
  hw.output %q, %0 : i18, i18
}
