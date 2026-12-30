(* blackbox, area = 1 *) module DFF (output Q, input C, D); endmodule
(* blackbox, area = 1 *) module DELAY4 (output Q, input C, D); endmodule
(* blackbox, area = 1.5 *) module DELAY8 (output Q, input C, D); endmodule
(* blackbox, area = 1, bel = "LOGIC_CELL", net_delay = 0 *) module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3); endmodule
