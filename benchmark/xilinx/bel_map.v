module INV (input I, output O);
    SLICE_LUTX #(.INIT(2'b01)) _TECHMAP_REPLACE_ (.A1(I), .O6(O));
endmodule

module LUT1 (input I0, output O);
    parameter [1:0] INIT = 0;
    SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.A1(I0), .O6(O));
endmodule

module LUT2 (input I0, I1, output O);
    parameter [3:0] INIT = 0;
    SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.A1(I0), .A2(I1), .O6(O));
endmodule

module LUT3 (input I0, I1, I2, output O);
    parameter [7:0] INIT = 0;
    SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.A1(I0), .A2(I1), .A3(I2), .O6(O));
endmodule

module LUT4 (input I0, I1, I2, I3, output O);
    parameter [15:0] INIT = 0;
    SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.A1(I0), .A2(I1), .A3(I2), .A4(I3), .O6(O));
endmodule

module LUT5 (input I0, I1, I2, I3, I4, output O);
    parameter [31:0] INIT = 0;
    SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.A1(I0), .A2(I1), .A3(I2), .A4(I3), .A5(I4), .O6(O));
endmodule

module LUT6 (input I0, I1, I2, I3, I4, I5, output O);
    parameter [63:0] INIT = 0;
    SLICE_LUTX #(.INIT(INIT)) _TECHMAP_REPLACE_ (.A1(I0), .A2(I1), .A3(I2), .A4(I3), .A5(I4), .A6(I5), .O6(O));
endmodule

module FDRE (output Q, input C, CE, D, R);
    parameter [0:0] INIT = 0;
    parameter [0:0] IS_C_INVERTED = 0;
    parameter [0:0] IS_D_INVERTED = 0;
    parameter [0:0] IS_R_INVERTED = 0;
    generate
        if (IS_C_INVERTED || IS_D_INVERTED || IS_R_INVERTED) begin
            wire _TECHMAP_FAIL_ = 1;
        end else begin
            SLICE_FFX #(.INIT(INIT), .SRVAL(1'b0)) _TECHMAP_REPLACE_ (.CK(C), .CE(CE), .D(D), .SR(R), .Q(Q));
        end
    endgenerate
endmodule

module FDSE (output Q, input C, CE, D, S);
    parameter [0:0] INIT = 1;
    parameter [0:0] IS_C_INVERTED = 0;
    parameter [0:0] IS_D_INVERTED = 0;
    parameter [0:0] IS_S_INVERTED = 0;
    generate
        if (IS_C_INVERTED || IS_D_INVERTED || IS_S_INVERTED) begin
            wire _TECHMAP_FAIL_ = 1;
        end else begin
            SLICE_FFX #(.INIT(INIT), .SRVAL(1'b1)) _TECHMAP_REPLACE_ (.CK(C), .CE(CE), .D(D), .SR(S), .Q(Q));
        end
    endgenerate
endmodule

module IBUF (input I, output O);
    PAD pad (.PAD(I));
    IOB33_INBUF_EN _TECHMAP_REPLACE_ (.PAD(I), .OUT(O));
endmodule

module OBUF (input I, output O);
    PAD pad (.PAD(O));
    IOB33_OUTBUF _TECHMAP_REPLACE_ (.IN(I), .OUT(O));
endmodule

module BUFG (input I, output O);
    BUFG_BUFG _TECHMAP_REPLACE_ (.I0(I), .O(O));
endmodule

module CARRY4 (output [3:0] CO, O, input CI, CYINIT, input [3:0] DI, S);
    parameter [0:0] _TECHMAP_CONSTMSK_CI_ = 0;
    parameter [0:0] _TECHMAP_CONSTVAL_CI_ = 0;
    parameter [0:0] _TECHMAP_CONSTMSK_CYINIT_ = 0;
    parameter [0:0] _TECHMAP_CONSTVAL_CYINIT_ = 0;
    generate
        if (_TECHMAP_CONSTMSK_CI_) begin
            CARRY4 _TECHMAP_REPLACE_ (
                .CYINIT(_TECHMAP_CONSTVAL_CI_ === 1'b1 ? 1'b1 : CYINIT),
                .DI0(DI[0]), .DI1(DI[1]), .DI2(DI[2]), .DI3(DI[3]),
                .S0(S[0]), .S1(S[1]), .S2(S[2]), .S3(S[3]),
                .CO0(CO[0]), .CO1(CO[1]), .CO2(CO[2]), .CO3(CO[3]),
                .O0(O[0]), .O1(O[1]), .O2(O[2]), .O3(O[3])
            );
        end else if (_TECHMAP_CONSTMSK_CYINIT_ && _TECHMAP_CONSTVAL_CYINIT_ !== 1'b1) begin
            CARRY4 _TECHMAP_REPLACE_ (
                .CIN(CI),
                .DI0(DI[0]), .DI1(DI[1]), .DI2(DI[2]), .DI3(DI[3]),
                .S0(S[0]), .S1(S[1]), .S2(S[2]), .S3(S[3]),
                .CO0(CO[0]), .CO1(CO[1]), .CO2(CO[2]), .CO3(CO[3]),
                .O0(O[0]), .O1(O[1]), .O2(O[2]), .O3(O[3])
            );
        end else begin
            wire _TECHMAP_FAIL_ = 1;
        end
    endgenerate
endmodule
