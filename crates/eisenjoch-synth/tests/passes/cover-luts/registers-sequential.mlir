// RUN: opt --technology=../../technologies/xc7 --passes=hw.module(hw-aggregate-to-comb,convert-comb-to-synth{additional-legal-ops=comb.add,comb.sub,comb.mul,comb.icmp}),cover-luts %s | FileCheck %s

// CHECK-LABEL: hw.module @closed_path(
// CHECK:      [[BIT:%.+]] = comb.extract %r from 0 : (i2) -> i1
// CHECK:      comb.truth_table {{.*}}[[BIT]]
// CHECK:      [[NEXT:%.+]] = comb.concat
// CHECK-NEXT: %r = seq.firreg [[NEXT]] clock %clk : i2
// CHECK-NEXT: hw.output %r : i2
hw.module @closed_path(in %clk : !seq.clock, in %a : i2, in %b : i2, in %en : i1, out y : i2) {
  %0 = comb.xor %r, %a : i2
  %1 = comb.and %0, %b : i2
  %2 = comb.mux %en, %1, %r : i2
  %r = seq.firreg %2 clock %clk : i2
  hw.output %r : i2
}
