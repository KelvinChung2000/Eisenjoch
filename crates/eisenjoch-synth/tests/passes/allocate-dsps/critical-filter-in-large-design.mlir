// RUN: opt --technology=../../technologies/xc7 --passes=allocate-dsps,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @filter(
// CHECK-NOT:   comb.add {{.+}} : i5
// CHECK:       hw.output
hw.module @filter(in %a : i4, in %b : i4, in %c : i4, in %d : i4, out y : i14) {
  %c0_i10 = hw.constant 0 : i10
  %c45_i14 = hw.constant 45 : i14
  %c201_i14 = hw.constant 201 : i14
  %0 = comb.concat %c0_i10, %a : i10, i4
  %1 = comb.concat %c0_i10, %b : i10, i4
  %2 = comb.concat %c0_i10, %c : i10, i4
  %3 = comb.concat %c0_i10, %d : i10, i4
  %4 = comb.mul %0, %c45_i14 : i14
  %5 = comb.mul %1, %c201_i14 : i14
  %6 = comb.mul %2, %c201_i14 : i14
  %7 = comb.mul %3, %c45_i14 : i14
  %8 = comb.add %4, %5, %6, %7 : i14
  hw.output %8 : i14
}

hw.module @rest(in %a : i50000, in %b : i50000, out y : i50000) {
  %0 = comb.xor %a, %b : i50000
  hw.output %0 : i50000
}
