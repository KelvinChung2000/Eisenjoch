(* blackbox *)
module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3);
endmodule

(* blackbox *)
module DFFE #(parameter START = 0) (
	(* clkbuf_sink *) input C,
	input E, D,
	output Q
);
endmodule

(* blackbox *)
module CARRY (input A, B, CI, output S, CO);
endmodule

(* blackbox *)
module MUL16 #(parameter HOLDS = 0) (
	(* clkbuf_sink *) input C,
	input E,
	input [15:0] A, B,
	output [31:0] P
);
endmodule

(* blackbox *)
module RAM1K16 (
	(* clkbuf_sink *) input C,
	input WE, RE,
	input [9:0] WA, RA,
	input [15:0] D,
	output [15:0] Q
);
endmodule
