module LUT1 #(parameter [1:0] INIT = 0) (output O, input I0);
	SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.O6(O), .A1(I0));
endmodule

module LUT2 #(parameter [3:0] INIT = 0) (output O, input I0, I1);
	SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.O6(O), .A1(I0), .A2(I1));
endmodule

module LUT3 #(parameter [7:0] INIT = 0) (output O, input I0, I1, I2);
	SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.O6(O), .A1(I0), .A2(I1), .A3(I2));
endmodule

module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3);
	SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.O6(O), .A1(I0), .A2(I1), .A3(I2), .A4(I3));
endmodule

module LUT5 #(parameter [31:0] INIT = 0) (output O, input I0, I1, I2, I3, I4);
	SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.O6(O), .A1(I0), .A2(I1), .A3(I2), .A4(I3), .A5(I4));
endmodule

module LUT6 #(parameter [63:0] INIT = 0) (output O, input I0, I1, I2, I3, I4, I5);
	SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.O6(O), .A1(I0), .A2(I1), .A3(I2), .A4(I3), .A5(I4), .A6(I5));
endmodule

module INV (output O, input I);
	SLICE_LUTX #(.INIT(2'b01)) _TECHMAP_REPLACE_ (.O6(O), .A1(I));
endmodule

/// A mux of a slice takes its data from LUTs of the slice only.
module MUXF7 (output O, input I0, I1, S);
	wire low, high;
	(* FEED_THROUGH *) SLICE_LUTX #(.INIT(2'b10)) low_through (.O6(low), .A1(I0));
	(* FEED_THROUGH *) SLICE_LUTX #(.INIT(2'b10)) high_through (.O6(high), .A1(I1));
	(* TIMING_VARIANTS = "F7MUX" *) SELMUX2_1 _TECHMAP_REPLACE_ (.OUT(O), .\0 (low), .\1 (high), .S0(S));
endmodule

module MUXF8 (output O, input I0, I1, S);
	(* TIMING_VARIANTS = "F8MUX" *) SELMUX2_1 _TECHMAP_REPLACE_ (.OUT(O), .\0 (I0), .\1 (I1), .S0(S));
endmodule

module FDRE #(parameter [0:0] INIT = 0) (output Q, input C, CE, D, R);
	slice_flip_flop #(.INIT(INIT), .SRVAL(0), .SRTYPE("SYNC"), .IS_C_INVERTED(0)) _TECHMAP_REPLACE_ (.Q(Q), .C(C), .CE(CE), .SR(R), .D(D));
endmodule

module FDRE_1 #(parameter [0:0] INIT = 0) (output Q, input C, CE, D, R);
	slice_flip_flop #(.INIT(INIT), .SRVAL(0), .SRTYPE("SYNC"), .IS_C_INVERTED(1)) _TECHMAP_REPLACE_ (.Q(Q), .C(C), .CE(CE), .SR(R), .D(D));
endmodule

module FDSE #(parameter [0:0] INIT = 1) (output Q, input C, CE, D, S);
	slice_flip_flop #(.INIT(INIT), .SRVAL(1), .SRTYPE("SYNC"), .IS_C_INVERTED(0)) _TECHMAP_REPLACE_ (.Q(Q), .C(C), .CE(CE), .SR(S), .D(D));
endmodule

module FDSE_1 #(parameter [0:0] INIT = 1) (output Q, input C, CE, D, S);
	slice_flip_flop #(.INIT(INIT), .SRVAL(1), .SRTYPE("SYNC"), .IS_C_INVERTED(1)) _TECHMAP_REPLACE_ (.Q(Q), .C(C), .CE(CE), .SR(S), .D(D));
endmodule

module FDCE #(parameter [0:0] INIT = 0) (output Q, input C, CE, D, CLR);
	slice_flip_flop #(.INIT(INIT), .SRVAL(0), .SRTYPE("ASYNC"), .IS_C_INVERTED(0)) _TECHMAP_REPLACE_ (.Q(Q), .C(C), .CE(CE), .SR(CLR), .D(D));
endmodule

module FDCE_1 #(parameter [0:0] INIT = 0) (output Q, input C, CE, D, CLR);
	slice_flip_flop #(.INIT(INIT), .SRVAL(0), .SRTYPE("ASYNC"), .IS_C_INVERTED(1)) _TECHMAP_REPLACE_ (.Q(Q), .C(C), .CE(CE), .SR(CLR), .D(D));
endmodule

module FDPE #(parameter [0:0] INIT = 1) (output Q, input C, CE, D, PRE);
	slice_flip_flop #(.INIT(INIT), .SRVAL(1), .SRTYPE("ASYNC"), .IS_C_INVERTED(0)) _TECHMAP_REPLACE_ (.Q(Q), .C(C), .CE(CE), .SR(PRE), .D(D));
endmodule

module FDPE_1 #(parameter [0:0] INIT = 1) (output Q, input C, CE, D, PRE);
	slice_flip_flop #(.INIT(INIT), .SRVAL(1), .SRTYPE("ASYNC"), .IS_C_INVERTED(1)) _TECHMAP_REPLACE_ (.Q(Q), .C(C), .CE(CE), .SR(PRE), .D(D));
endmodule

/// The slice has the constants of an enable that is always on and of a reset that is always
/// off, so these pins stay open.
module slice_flip_flop #(
	parameter [0:0] INIT = 0, SRVAL = 0, IS_C_INVERTED = 0,
	parameter SRTYPE = "SYNC",
	parameter [0:0] _TECHMAP_CONSTVAL_CE_ = 1'bx, _TECHMAP_CONSTVAL_SR_ = 1'bx
) (output Q, input C, CE, SR, D);
	localparam CLOCK = IS_C_INVERTED ? "NEGEDGE" : "POSEDGE";
	localparam string TIMING = IS_C_INVERTED ? "SLICE_FFX_NEGEDGE" : "SLICE_FFX";
	generate
		case ({_TECHMAP_CONSTVAL_CE_ === 1'b1, _TECHMAP_CONSTVAL_SR_ === 1'b0})
			2'b00:
				(* TIMING_VARIANTS = TIMING, MODE_CK = CLOCK, MODE_SR = SRTYPE *)
				SLICE_FFX #(.INIT(INIT), .SRVAL(SRVAL), .SRTYPE(SRTYPE), .IS_C_INVERTED(IS_C_INVERTED)) _TECHMAP_REPLACE_ (.Q(Q), .CK(C), .D(D), .CE(CE), .SR(SR));
			2'b01:
				(* TIMING_VARIANTS = TIMING, MODE_CK = CLOCK *)
				SLICE_FFX #(.INIT(INIT), .SRVAL(SRVAL), .SRTYPE(SRTYPE), .IS_C_INVERTED(IS_C_INVERTED)) _TECHMAP_REPLACE_ (.Q(Q), .CK(C), .D(D), .CE(CE));
			2'b10:
				(* TIMING_VARIANTS = TIMING, MODE_CK = CLOCK, MODE_SR = SRTYPE *)
				SLICE_FFX #(.INIT(INIT), .SRVAL(SRVAL), .SRTYPE(SRTYPE), .IS_C_INVERTED(IS_C_INVERTED)) _TECHMAP_REPLACE_ (.Q(Q), .CK(C), .D(D), .SR(SR));
			2'b11:
				(* TIMING_VARIANTS = TIMING, MODE_CK = CLOCK *)
				SLICE_FFX #(.INIT(INIT), .SRVAL(SRVAL), .SRTYPE(SRTYPE), .IS_C_INVERTED(IS_C_INVERTED)) _TECHMAP_REPLACE_ (.Q(Q), .CK(C), .D(D));
		endcase
	endgenerate
endmodule
