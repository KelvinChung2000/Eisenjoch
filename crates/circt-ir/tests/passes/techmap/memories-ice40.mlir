// RUN: opt --technology=tests/technologies/ice40 --passes=map-memories,techmap{map=cells},canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @clocks(
// CHECK-NOT: seq.firreg
// CHECK: hw.instance "m.0.0" @SB_RAM40_4K<WRITE_MODE: i32 = 0, READ_MODE: i32 = 0>(RCLK: {{%.+}}: i1, RCLKE: %re: i1,{{.+}}WDATA: %d: i16)
hw.module @clocks(in %c : !seq.clock, in %e : !seq.clock, in %w : i8, in %r : i8, in %d : i16, in %we : i16, in %re : i1, out q : i16) {
  %true = hw.constant true
  %m = seq.firmem 0, 1, undefined, undefined : <256 x 16, mask 16>
  %0 = seq.firmem.read_port %m[%r], clock %e : <256 x 16, mask 16>
  seq.firmem.write_port %m[%w] = %d, clock %c enable %true mask %we : <256 x 16, mask 16>, i16
  %1 = comb.mux %re, %0, %q : i16
  %q = seq.firreg %1 clock %e : i16
  hw.output %q : i16
}

// CHECK-LABEL: hw.module @lanes(
// CHECK: [[READS:%.+]] = seq.firreg
// CHECK: [[WORD:%.+]] = hw.instance "m.0.0" @SB_SPRAM256KA(ADDRESS: %a: i14, DATAIN: %d: i16, MASKWREN: %we: i4
// CHECK: comb.mux [[READS]], [[WORD]], {{%.+}} : i16
hw.module @lanes(in %c : !seq.clock, in %a : i14, in %d : i16, in %we : i4, out q : i16) {
  %true = hw.constant true
  %none = hw.constant 0 : i4
  %m = seq.firmem 0, 1, old, port_order : <16384 x 16, mask 4>
  %0 = seq.firmem.read_port %m[%a], clock %c : <16384 x 16, mask 4>
  seq.firmem.write_port %m[%a] = %d, clock %c enable %true mask %we : <16384 x 16, mask 4>, i4
  %reads = comb.icmp eq %we, %none : i4
  %1 = comb.mux %reads, %0, %q : i16
  %q = seq.firreg %1 clock %c : i16
  hw.output %q : i16
}
