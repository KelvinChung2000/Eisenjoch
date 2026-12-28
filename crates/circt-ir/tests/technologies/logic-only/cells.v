(* blackbox, area = 1 *) module LUT1 #(parameter [1:0] INIT = 0) (output O, input I0); endmodule
(* blackbox, area = 1 *) module LUT2 #(parameter [3:0] INIT = 0) (output O, input I0, I1); endmodule
(* blackbox, area = 1 *) module LUT3 #(parameter [7:0] INIT = 0) (output O, input I0, I1, I2); endmodule
(* blackbox, area = 1, bel = "LOGIC_CELL", net_delay = 300 *) module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3); endmodule
(* blackbox *) module INV (output O, input I); endmodule
(* blackbox, bel = "CARRY4" *) module CARRY4 ((* chain_out = "CO3" *) output [3:0] CO, output [3:0] O, (* chain_in = "CIN", dedicated *) input CI, input CYINIT, input [3:0] DI, S); endmodule
(* blackbox, area = 0.5 *) module FDRE #(parameter [0:0] INIT = 0) (output Q, (* clkbuf_sink *) input C, input CE, D, R); endmodule
(* blackbox, area = 0.5 *) module FDSE #(parameter [0:0] INIT = 1) (output Q, (* clkbuf_sink *) input C, input CE, D, S); endmodule
