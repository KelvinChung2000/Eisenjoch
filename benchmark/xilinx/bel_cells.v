(* blackbox *)
module SLICE_LUTX (input A1, A2, A3, A4, A5, A6, output O6);
    parameter [63:0] INIT = 0;
endmodule

(* blackbox *)
module SLICE_FFX (input CK, CE, D, SR, output Q);
    parameter [0:0] INIT = 0;
    parameter [0:0] SRVAL = 0;
endmodule

(* blackbox *)
module IOB33_INBUF_EN (input PAD, output OUT);
endmodule

(* blackbox *)
module IOB33_OUTBUF (input IN, output OUT);
endmodule

(* blackbox *)
module BUFG_BUFG (input I0, output O);
endmodule

(* blackbox, keep *)
module PAD (input PAD);
endmodule

(* blackbox *)
module CARRY4_BEL (
    input CIN, CYINIT, DI0, DI1, DI2, DI3, S0, S1, S2, S3,
    output CO0, CO1, CO2, CO3, O0, O1, O2, O3
);
    parameter PRECYINIT = "GND";
endmodule
