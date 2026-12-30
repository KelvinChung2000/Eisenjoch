// RUN: opt --technology=../../technologies/xc7 --passes=map-memories,techmap{map=cells},canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @lut_ram(
// CHECK: hw.instance "m.0.0" @RAM32M<{{.+}}>(ADDRA: %r: i5, ADDRB: %r: i5, ADDRC: %r: i5, ADDRD: %w: i5, {{.+}}WE: %we: i1)
hw.module @lut_ram(in %clk : !seq.clock, in %w : i5, in %r : i5, in %d : i6, in %we : i1, out q : i6) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 6>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <32 x 6>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <32 x 6>
  hw.output %0 : i6
}

// CHECK-LABEL: hw.module @block_ram(
// CHECK-DAG: [[WRITE:%.+]] = comb.concat %w, %c0_i4 : i10, i4
// CHECK-DAG: [[READ:%.+]] = comb.concat %r, %c0_i4 : i10, i4
// CHECK: hw.instance "m.0.0" @RAMB18E1<{{.+}}READ_WIDTH_B: i32 = 18, WRITE_WIDTH_A: i32 = 18,{{.+}}WRITE_MODE_A: none = "READ_FIRST",{{.+}}ENBWREN: %re: i1,{{.+}}ADDRARDADDR: [[WRITE]]: i14, ADDRBWRADDR: [[READ]]: i14,
hw.module @block_ram(in %clk : !seq.clock, in %w : i10, in %r : i10, in %d : i18, in %we : i1, in %re : i1, out q : i18) {
  %m = seq.firmem 0, 1, old, port_order : <1024 x 18>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <1024 x 18>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <1024 x 18>
  %1 = comb.mux %re, %0, %q : i18
  %q = seq.firreg %1 clock %clk : i18
  hw.output %q : i18
}
