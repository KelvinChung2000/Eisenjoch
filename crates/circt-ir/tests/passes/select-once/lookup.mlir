// RUN: opt --passes=select-once,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @distinct_elements(
// CHECK-DAG: [[LOW:%.+]] = comb.mux {{%.+}}, %c, %d : i8
// CHECK-DAG: [[HIGH:%.+]] = comb.mux {{%.+}}, %a, %b : i8
// CHECK: [[TOP:%.+]] = comb.extract %i from 1 : (i2) -> i1
// CHECK-NEXT: [[VALUE:%.+]] = comb.mux [[TOP]], [[HIGH]], [[LOW]] : i8
// CHECK-NEXT: hw.output [[VALUE]]
hw.module @distinct_elements(in %i : i2, in %a : i8, in %b : i8, in %c : i8, in %d : i8, out y : i8) {
  %0 = hw.array_create %a, %b, %c, %d : i8
  %1 = hw.array_get %0[%i] : !hw.array<4xi8>, i2
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @repeated_element(
// CHECK: [[VALUE:%.+]] = comb.mux {{%.+}}, %a, %b : i8
// CHECK-NEXT: hw.output [[VALUE]]
hw.module @repeated_element(in %i : i2, in %a : i8, in %b : i8, out y : i8) {
  %0 = hw.array_create %a, %b, %a, %a : i8
  %1 = hw.array_get %0[%i] : !hw.array<4xi8>, i2
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @length_is_no_power_of_two(
// CHECK: [[LOW:%.+]] = comb.mux {{%.+}}, %b, %c : i8
// CHECK: [[VALUE:%.+]] = comb.mux {{%.+}}, %a, [[LOW]] : i8
// CHECK-NEXT: hw.output [[VALUE]]
hw.module @length_is_no_power_of_two(in %i : i2, in %a : i8, in %b : i8, in %c : i8, out y : i8) {
  %c0_i2 = hw.constant 0 : i2
  %c3_i2 = hw.constant 3 : i2
  %outside = comb.icmp eq %i, %c3_i2 : i2
  %index = comb.mux %outside, %c0_i2, %i : i2
  %0 = hw.array_create %a, %b, %c : i8
  %1 = hw.array_get %0[%index] : !hw.array<3xi8>, i2
  hw.output %1 : i8
}
