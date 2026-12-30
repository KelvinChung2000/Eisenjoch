// RUN: opt --technology=../../technologies/fabulous --passes=map-memories,techmap{map=cells},canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @asynchronous(
// CHECK: hw.instance "m.0.0" @RegFile_32x4<AD_reg: i1 = false, BD_reg: i1 = false>(D0: {{%.+}}: i1,{{.+}}W_en: %we: i1,
hw.module @asynchronous(in %clk : !seq.clock, in %w : i5, in %a : i5, in %b : i5, in %d : i4, in %we : i1, out p : i4, out q : i4) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 4>
  %0 = seq.firmem.read_port %m[%a], clock %clk : <32 x 4>
  %1 = seq.firmem.read_port %m[%b], clock %clk : <32 x 4>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <32 x 4>
  hw.output %0, %1 : i4, i4
}

// CHECK-LABEL: hw.module @registered(
// CHECK-NOT: seq.firreg
// CHECK: hw.instance "m.0.0" @RegFile_32x4<AD_reg: i1 = true, BD_reg: i1 = true>
hw.module @registered(in %clk : !seq.clock, in %w : i5, in %a : i5, in %b : i5, in %d : i4, in %we : i1, out p : i4, out q : i4) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 4>
  %0 = seq.firmem.read_port %m[%a], clock %clk : <32 x 4>
  %1 = seq.firmem.read_port %m[%b], clock %clk : <32 x 4>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <32 x 4>
  %p = seq.firreg %0 clock %clk : i4
  %q = seq.firreg %1 clock %clk : i4
  hw.output %p, %q : i4, i4
}
